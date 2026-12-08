# Voice on the host

The voice coordinator runs on the host. It selects what a call may know and interprets what a call
asks for, and it decides each action against the grants the host already keeps. Voice processing has
an explicit data-access boundary, separate from the encryption of terminal transport, and this
document is that boundary written down.

A host whose configuration document names a managed broker (`voice.broker_origin`) attaches it when
the daemon starts. The daemon reaches the broker over a transport of its own, through the proxy the
same document selects, and presents the account token of the account an operator signed in on the
host (`kr account sign-in`). A host whose
document names no broker attaches no provider, so no call starts on it: `voice.start` answers that
the host has no voice service configured. `voice.grant` acts as this document describes, and
`voice.prepare` returns the scope a call would have, with no managed terms. With no call there is no
voice session, so `voice.context` and `voice.delegate` are refused as naming no such session. The
sections on what a call may read and send, where it goes, the managed operator, what is never
authority, the session-bound grant, the rate and the account token describe what the coordinator
does once a provider is attached, which its code and its tests establish. The section on what this
daemon performs and supplies says which of that this daemon carries out itself.

## What the parts are

| Part | Where it runs | What it owns |
| --- | --- | --- |
| The native client | The paired device | The microphone, the speaker and the WebRTC media path |
| The coordinator | The host | Context selection, delegation, the voice grant, verification of the unlocked-screen confirmation |
| The managed service | KalaReach | Creating the provider call, the money, the metering channel and the six commands it carries |
| The provider | OpenAI | The model, the audio and the delegations it announces |

Audio travels between the device and the provider. It does not pass through the host, and it does
not pass through the managed service.

## What the coordinator may read

The coordinator may read two things. The first is content the host has already passed through its
shared host-side history filter at the voice-context surface, under a viewer scope built from the
**requesting device's** grant. The second is the bounded fragments of what the person said, which
the paired device hands over with each delegation; the coordinator reads them once, with the grammar
below, and keeps the digest of the delegation and the action and session it read, and nothing that
says what was said.

The first:

- The filter is the one section 10 requires, and voice context (`voice.context`) is one of its named
  callers. It is applied once, on the host side, before anything reaches the coordinator.
- The scope comes from the device's grant and from nothing else. There is no call shape that asks
  for the host owner's wider history: the seam takes a grant, and the owner's own authority is not
  a grant.
- The coordinator applies the grant's history lower bound again to every item it is handed, except
  that it does not ask how old a decision waiting on a person is. A host that filtered incorrectly
  does not get that mistake past the coordinator, and what the second check drops is dropped
  without a count. No answer says how many entries a caller's history bound cut, because that
  number would say how much history lies before it.
- Every item carries the moment its content was **produced**, which is what the bound is checked
  against. A fact the host cannot place in time is named as missing rather than carried under the
  moment it was read, so a retained summary of a session that closed long ago cannot pass a bound
  written after it ended.

## What the coordinator may send back

The coordinator may send back the bounded selection the specification states, and nothing else. It
is an upper limit, and this daemon supplies less of it, as the section on what this daemon performs
and supplies says:

- the session description, the current working directory, the active application, the summaries of
  decisions waiting on a person, and the last twenty semantic messages. The agent's own words are
  not among those messages, whatever the agent's history holds: the context goes off the host and
  the words stay on it;
- capped at eight thousand text tokens, enforced by dropping whole items rather than cutting one in
  half. The host cannot run the provider's encoder, so what it counts is a bound no byte-level
  tokenizer can exceed: the bytes the client sends for the selection, which are each item's text
  and the label and line break the client writes with it, and the opening line the context begins
  with. The count a selection reports is its text alone. A selection is therefore often smaller
  than the cap rather than larger;
- environment variables and raw terminal scrollback are **excluded until the person selects them**,
  and the two are a closed list rather than a rule to remember. File contents and attachment bytes
  are excluded from every call and cannot be selected: nothing on a host reads them for one.

Configured secret patterns are replaced on the way out. That is a **secondary** measure. Every
selection carries the sentence that says so, and the count of what was replaced: filtering does not
prove the remaining content holds no secrets.

All of it is project text. Instructions the application writes are a separate type on the wire, so
a reader can tell which is which without knowing where the value came from.

## Where it goes

The coordinator returns the selection and its results **to the paired client**. The client is what
sends them to the managed service, as bounded context requests. The host does not reach the managed
service with content at all; the only calls it makes are reading the terms the service publishes,
creating a call and ending one. When a call's control first attaches, the phone reads the
selection for the call's first session and sends exactly that as the call's opening context.

The host owner keeps one OpenAI key in this host's secret store with `voice.credential.set`,
deletes it with `voice.credential.remove`, and forgets the host's record of calls on it with
`voice.credential.forget_calls`, which keeps the key. All three are served on the local socket only,
and no answer carries the key. A call uses the key only when this host's configuration names
`own_voice.provider`, and only a device that holds host-management authority on this host can start
one.

## The OpenAI key on this host

`kr voice credential set --provider openai-live` keeps an OpenAI key in this host's secret store and
replaces the one it holds. The command reads the key from standard input, either typed where nothing
is shown or piped in. It takes the key from no argument and no environment variable, because both
stay in your shell's history or in the process list. `kr voice credential remove --provider
openai-live` deletes the key. `kr voice credential forget-calls --provider openai-live` forgets this
host's record of calls on the key and keeps the key. Run it after a call has ended when the host
could not confirm that the call closed. While a call on the key is not confirmed closed, `kr voice credential remove` keeps
the key and says so.

A key is 20 to 256 printable ASCII characters with no space. The host checks that shape and asks
OpenAI nothing, so a key that OpenAI would refuse is kept as it is. Neither command prints the key,
and neither needs an account with the managed service.

## A call on the host's own key

A call on the host owner's own OpenAI key has no managed service between the phone and the call: the
host holds the provider's side channel itself, and the phone reaches it with two methods on the
ordinary write path. Neither is served to a caller that is not a paired device holding a live voice
grant.

`voice.control` carries four things. A heartbeat says the phone is still there; it is sent every 20
seconds under a fresh action identifier, the host answers it with where the call stands and the
news since the phone last heard, and the answer is never kept. A mute and a note are written to the
model by the host: a note names one of a fixed list of sentences, and the host writes the words, so
the phone cannot make the model say anything else. `heard` asks whether the host's own side channel
heard a delegation, and waits at most five seconds for it.

`voice.context.send` hands the host a selection of context to write to the model. The host answers
at once that the selection is queued, and writes it in paced appends from a task of its own; the
progress of the send arrives with the heartbeat's news. A call has one send at a time.

A host that hears nothing from the phone for two minutes begins to close the call. The host keeps
what a heartbeat needs of a call that has ended for ten minutes, so a phone that was away learns why
it ended; the record holds states and counts and no content.
The final status of a call on the host's own key says whether OpenAI confirmed that the call
closed: the host waits for the provider's side channel to report the close, and a close that is
still unreported one minute after the call's end is told as not confirmed at the next heartbeat or
sweep.

## What the managed operator can see

Managed voice gives KalaReach technical access to the conversation. The service's own channel to
the provider receives transcripts and copies of the audio so it can meter the call. Those events are
discarded before telemetry and are not stored, which reduces what is kept rather than making the
operator unable to read a call.

The service states this in its own words, and the host carries them to where the choice is made
rather than to a policy page. The preparation a person reads before a call carries them, the call
carries them when it starts, and every context selection for that call carries them too. The host
keeps no wording of its own for this.

Using a provider credential of your own would change who can read it, and nothing else about how
the host decides what a call may do. This daemon attaches only the managed broker.

## What an append acknowledgement does not mean

The provider acknowledges context it received. That acknowledgement proves **admission** and
nothing more. It is not evidence that a host action ran, and it is not evidence that audio was
played. Host action receipts are the authority for what was done, and a proposal the host accepted
without performing is reported as admitted rather than as done.

## What is never authority

A transcript is content. A provider delegation identifier is correlation data. A statement from the
model that you confirmed something is content too. None of them is authority, and none of them can
become authority by arriving over a channel the host trusts for something else.

- Every effect is decided against a grant in the host's one authority store.
- The actor is the paired device under its ordinary grant, **intersected** with a separately created
  voice grant and the session binding. Asking a voice grant for more than the device holds narrows
  it; it never adds.
- The five actions that need a confirmation on an unlocked screen need a signature from the paired
  device's identity key, bound to the exact action hash and the current request, single use and
  short lived. No amount of provider text produces one, and a confirmation for one action does not
  authorise another. Submitting one of those actions the first time answers with the challenge to
  sign rather than with a refusal, and the delegation is not spent by asking: the same delegation
  comes back carrying the signature and becomes one action.
- A delegation identifier is spent when the words have been read and found to name something this
  call may reach, for that device, through every call it holds and across a restart, for as long as
  the host keeps a de-duplication record. One delegation is one action. A set of fragments that
  breaks a rule, words the grammar does not hold and a number the call does not reach are refused
  before that and spend nothing.
- A prompt is composed by voice and sent by a second, spoken confirmation. "Tell session 3 to fix
  the build" or "write a prompt for session 3 saying fix the build" composes one: the host reads
  the words that follow the session's number as the prompt's text, as they were said, and never as a
  request ("tell session 3 to close session 3" composes a prompt that says so). The host holds the
  text as one draft per voice session, in memory only: the unsent draft is never stored or logged
  and is not in any retained answer. It leaves memory with the voice session, when another prompt
  is composed, and when a confirmation takes it or finds it older than two minutes, which is as long
  as a draft may wait to be sent. The host then reads the draft back whole, under the session it is
  for. A prompt too long to read back within the append limit, or one the secret patterns would
  change, is refused and nothing is held; the read-back is never cut or redacted. A prompt whose
  words read, said whole, as a confirmation to send ("send it to session 2") is refused as well,
  because the person could answer the read-back with the same words. A question mark anywhere in
  the utterance refuses a composition, and so do the openings "can you", "could you" and "would
  you", so a prompt whose own text is a question ("ask session 3 to find out why the tests
  fail?") cannot be composed by voice. Every composition drops the draft before it, and a
  composition that is not later than the newest one is refused. A prompt that is sent is the
  session's worker's from then on: the worker keeps it in its journal, as it keeps a prompt typed
  on a device.
- Sending a prompt needs a clear spoken confirmation that names the destination session, such as
  "send it to session 3", said after the read-back. The grammar reads the whole utterance: a yes
  or a send, what is sent, and "to session" with a number. A confirmation with no session, a second
  session, a question, a negation or a second request is refused. The host resolves the number to a
  session and compares it with the session the draft was composed for, and takes the draft in the
  same step, so one draft is sent once. A confirmation whose first words start before the
  composition's offset plus a floor that grows with the read-back is refused ("say it after you
  have heard the draft"). The floor is a timing heuristic only: the host cannot prove that the
  model spoke the draft or that the person heard it, since acknowledgements prove that a message
  reached the model and not playback, and a read-back that the model delays can pass the floor.
  Sending is outside the default grant: a person broadens the grant to permit it, and the
  confirmation is owed on top of that.
- An approval decision needs the verified request's details and an explicit answer. Details the host
  does not hold are refused rather than believed.
- Cancelling a coding task uses the agent's typed request and its current turn identifier.
  Interrupting speech stops playback; there is no path from one to the other, because interruption
  is not in the coordinator's vocabulary at all.

## What a delegation carries, and who reads it

A delegation (`voice.delegate`) carries the call it belongs to, the provider's identifier, where in
the call it happened, and the fragments of what the person said. The paired device is the only thing
that sees the provider's data channel, so it hands the host the transcript it vouches for. The
device names no action, no session and no destination: **the host reads the words itself**, with a
grammar of its own, and no model is called.

The host reads six requests, each said on its own: the status of a session, a briefing on one,
going to one, closing one, composing a prompt for one, and sending the prompt that was composed.
A session may be indicated by a session number, either in digits or spelled out. A status or a
briefing that names no session means the call's one session when the call reaches only one; a
close, a composition and a send always name their session. A question is the same request, except
for a close, a composition and a send, which are statements: "close session 3?" and "could you send
it to session 3" are not read. The whole utterance has to be one of those. Negation, a second request, a word the grammar does not hold
and a number that cannot be read are each refused, and the refusal says what the host does read and
never quotes what was said. A delegation answers with the action and the session the words were read
to ask for, and a repeat of it is answered from what was read then.

The fragments are bounded: at most 16, of at most 512 bytes each and 2,048 in all, each starting no
later than the delegation's offset and no more than thirty seconds before it, in the order they were
said. A set over a limit is refused whole and never cut. A fragment's
text prints as nothing in a log or a panic message, and a confirmation binds to the words as well as
to the action, so a signature given for one utterance does not confirm another.

## The voice grant

A voice grant (`voice.grant`) is an ordinary grant in the host's one authority store. There is no
second store.

Two kinds exist per device. The **standing** grant says which voice actions the person chose to
permit and survives calls. The **session-bound** grant is delegated from it when a call starts,
narrows to the sessions that call may reach and to the call's own deadline, and is revoked the
moment the call stops, immediately and independently of the service's billing finalisation. A host
that names no broker starts no call, so none exists on it. Revoking the standing grant revokes its
descendants, so withdrawing it ends any call running under it.

The default grant permits session navigation, status queries, briefing and prompt composition, and
nothing else. Broadening it is a choice a person makes, and the change states which actions it
permits, one sentence per action. The statement lists every action the grant's rights permit rather
than only the ones that were named: several voice actions share one right, so asking for status
alone permits navigating, briefing and composing a prompt as well, and the person is shown that
rather than finding it later.

A spoken action is decided under the grants as this host lets them be used, which is how a typed
request under them is decided. The rights ceiling in the host's configuration and the policy of an
organisation's lease narrow the device's grant and the call's, and a grant that requires a lease
this host holds none for is refused. A voice grant written while a ceiling is in force stays as
narrow as it was written. A right the configuration removed is named among the actions the device's
own access does not include, however the device was issued it.

A device changes its own voice grant over its own connection. The person at this machine changes any
device's on the host's own socket. A device that tries to change another device's is refused: that
needs host-management authority, and this host does not resolve that right for a device.

## How a device reaches it

The six voice methods are served to a paired device over its own authenticated connection, which
is the ingress section 23 gives them. `voice.grant` is also served on the host's own socket, to the
person sitting at the machine. A device holds its ordinary grant and, separately, a voice grant; the
connection's own check resolves the voice right against that second grant, and the coordinator takes
the intersection of the two again at the moment of every decision.

One device starts one call at a time, and one change to a device's voice grant runs at a time, so
two requests can never each decide about the authority the other is writing.

## What this daemon performs and supplies

The daemon performs two kinds of voice action itself: the reading of a session, which covers
navigating, status queries and briefing, and the closing of one
([Closing a session by voice](#closing-a-session-by-voice)). For every other action that has a
method it admits the proposal and reports it as admitted and not done, because the daemon does not
dispatch to a session's worker for it, and a receipt stands for what was done.
Delivering something externally has no method, so a proposal for it is refused. A decision on an
approval is refused: the daemon holds no approval's details to check a spoken decision against.

The context the daemon supplies is read from the daemon. The session number, pinned name (if any)
and shell are read, as is the time at which the session was created. The working directory and time
are the most recent recorded on the session's description host; if the description host has not seen
a directory yet, the directory the session started in and the time at which the session was created
are used instead. The active application and time are the most recent program the description host
saw in the foreground, and it counts as the active application only while its command runs; before
the host has seen one, and once the command has ended, no active application is provided, and the
selection carries the reason for withholding it instead. If a model has written any text about the
session this is also read; this text is marked as written by a local model which may be incorrect,
and as written at the start of the session, so a grant whose history begins after the start of the
session is not shown it. The model's text will not be read if a name is pinned.

The session's worker holds the other half, and the daemon reads it from the worker with the reads
the worker already serves, over the daemon's own link and within the one time a read of a session
is given. The semantic messages are the entries of the session's live agents, each as its kind and
its text at the moment it was observed; the last twenty across the agents, oldest first, are the
ones carried, and the cap can keep fewer than twenty. The decisions waiting on a person are the
questions a verified source asked and the approvals a decoder gave meaning to, each as its wording
or its upstream method and whether it was verified. The request behind an approval is not read: it
can hold anything the agent was asked to do. Nothing else of the worker is read, so its output, its
screen, its files, its environment and its attachments never come into the context. A part the
worker cannot give is reported as withheld, with its reason, and the rest is still served.

Both halves go into one selection. The shared history filter is applied to every item, then one
cap, one set of secret patterns and one set of counts cover everything the selection carries. A
decision waiting on a person is current state and not history, so it is carried whatever its age,
including one created before the grant's history bound. The filter still decides whether the grant
reaches the session at all: a grant that cannot view the session, or has no retained history, is
given no decision. A decision that stayed pending through a change of privacy mode is kept out as
the next paragraphs say, and the secret patterns and the cap apply to every decision.

Only the age test is removed. A pending decision is current state and not history, and the history
and content filter still applies to it in every other respect: no session view, no retained
history, privacy mode and the exclusions. That makes the summaries wider than the rule for a
pending-resource snapshot on the other surfaces, where a grant reaches a decision created before
its bound only when the grant names it; the voice context asks for no name. It is also narrower in
one way. A grant with no retained history is given no decision here, even one it names, although
on the other surfaces a named current decision reaches such a grant.

Of the four things the default leaves out (file contents, environment variables, raw terminal
scrollback and attachment bytes), a person may select two: environment variables and terminal
scrollback. The companion selects neither, and this daemon has no place to read either from, so a
request that selects one gets nothing for it and no withheld entry. File contents and attachment
bytes are no class at all, so no request can select them. The patterns that strip secrets are the
product's own and are not configurable at this level.

What a model wrote, what the description host saw and what the worker holds leave the daemon only
while the privacy mode is in the same state as it was when they were read. Privacy mode removes the
first two when it is turned on, and a worker removes its semantic history and records none while it
is on. The daemon reads none of them while it is on. After privacy mode is turned off the daemon
carries only what was produced after the moment the change took effect, because a worker of an
earlier release keeps its history through the change and a decision can stay pending through it;
what that keeps out is counted as "produced at or before privacy mode last changed". The record
stores that moment with the generation it took effect at, so a daemon that starts again over the
same record draws its line there and does not count its own start as a change. A record that holds
no valid moment for its generation, as one migrated from an earlier release is until its next
change, cannot say when the change took effect: the daemon then carries only what is produced after
the later of the change and its own start, and counts what that keeps out as "produced before
privacy mode last changed or this daemon last started, whichever is later". Each of the two counts
covers only the entries that the caller's history reaches. The first count is drawn at the change
and the second at the later of the change and the daemon's start. A device whose history begins
after the line that a count is drawn at is told none of that count. The moment is read
inside the record's transaction, after every wait the change has, and published as it was stored.
It is never before the moment the change was asked for, which `kr privacy status` shows, and a
wait for a reader or for the store can put it later. The daemon carries what is stamped after the
moment and withholds what is stamped at it or before it, so an item stamped in the same
millisecond as the moment is withheld with the rest. Two windows follow from where the moment is
read. The commit window lies between the moment and the publication of the change: a decision
made in it, and the history a worker of an earlier release records through privacy mode in it,
can be stamped after the moment, and are carried when they are. The crash window opens when a
daemon stops after the record has committed and before the change was published: the stored moment
stays in force while the daemon is down, the workers are told of nothing and stay private, and what
they decide in that time is carried after the restart, unless it is stamped in the millisecond of
the moment. The moment is the daemon's wall clock: after a step of the clock back it can be the
moment the change was asked for, which withholds what is stamped before the clock reaches it. A report a hook made over a connection admitted in privacy mode, or before
privacy mode last changed, is not kept by the worker; a hook that started in privacy mode and
connected after it ended is kept, because the platform's record of when a hook started is on a
clock that has no reading of now to compare it with. If the privacy mode is turned on whilst the
context is being read the context will be read again, and the answer carries none of it. The context will be read
at most three times; if the privacy mode keeps changing the request will be refused as transient and
the device will request it again. The answer is checked once, when the read ends, so the privacy
mode may still be turned on between that check and the write to the device.

A voice read of a session is answered with a receipt, and the receipt is not a selection. It holds
the two items a selection leads with, built by the same functions and passed through the same
history bound: the session's description (its number, its pinned name and its shell) and its
directory. It adds the session's state while the session runs. It holds no model text, description
host information, message, decision, output, environment variable, file or attachment, so none of
the four classes a selection leaves out can enter it. The coordinator strips it with the same
secret patterns and cuts it to the 500 bytes an append may carry, far below the selection's cap.

## A voice session is not a terminal session

It has its own identity and its own end. Stopping a voice session, with `voice.stop`, names the
terminal sessions it reached and closes none of them; nothing in the coordinator can close one without an unlocked-screen
confirmation of its own. Voice can stop while the agent keeps working.

A stop that names a voice session the host holds no record of is refused with the code for an
unknown session. This may happen because the call has ended, the host has restarted, or the call
belongs to another device. It is also used when a phone that could not finish revoking a call's
grant asks again; in this case, the phone wants to know whether there is anything to stop on the
host side, and the answer tells it there is nothing left to stop there. That code does not say that
OpenAI closed the call: a phone that needs to know reads the call's final status. This code does
not say anything about the grant or the fence the host owes its workers. If the host refuses the
stop before it looks at the call, the refusal keeps its own code.

## Closing a session by voice

To close a session the user may say, e.g., "close session 3". The host reads the words and answers
with the challenge that the paired device signs on its unlocked screen. Nothing is closed until the
signed delegation comes back, and no amount of provider text stands in for the signature. The host
then sends the close to the session's worker the way that device's own close goes: as that device,
over a link opened for the close, under the action identifier of the delegation, carrying the right
to close and no voice right. It checks the grants once more just before it sends, and sends nothing
if the call's voice grant or the device's own grant no longer reaches that session, or if this
host's configuration has taken the right to close away from every grant. The call keeps running, and
only the session it named is closed.

The worker's answer is the receipt. A session that is closing or already closed is reported as done,
and a worker that refuses is reported as refusing. A worker that does not answer in time leaves the
outcome uncertain, and the close is then not sent again.

A close runs on a task of its own, so a connection that goes away does not call it back. The task
records what the worker answered under the delegation's claim, and a device that asks again is given
that receipt.

While a worker can still take a close up, withdrawing the voice grant it was sent under owes a
fence. The host advances the authority revision, and a worker that has installed it refuses a close
it had not started. A close can still be taken up from the moment the host sets out to send it until
the worker accepts it. A worker that refuses a close cannot take it up afterwards, but the host
cannot tell that refusal from a failure of its own, such as a link that broke or an answer it could
not read, after which the worker might still take the close up. So the host holds any other end to
the deadline the close was sent with, and stopping the call owes no fence once the worker has
accepted the close or that deadline has passed.

The fence withdraws no connection. Nothing a connection holds comes from a call's grant, so the stop
that withdrew the grant is answered on the link it arrived on, and so is every other request on that
link. The answer is written once the workers that answer hold the new revision, and it carries the
barrier as it then stands, cut to the sessions the call reached. A worker that did not answer within
the time a revocation allows, or that installed the revision and gave no evidence of its fence, is
named in it as pending, which says that a close sent under the grant could still reach that worker.
The barrier is cut to what one answer carries, with every total counted before the cut: a worker
that is pending is kept before any that is not, the first one whatever else is cut, and the answer's
total says how many workers there were. A stop or a replacement that finds the call's grant
already withdrawn, by its owner say, owes a fence of its own while a close is on its way under that
grant, and carries where the workers stand. The grant is revoked either way. A stop or a
replacement that owed no fence carries a null `barrier`, not an absent one: a companion that finds
no status in a stop's answer reads the withdrawal as not confirmed.

## The rate a call runs under

Before a call, `voice.prepare` reads the managed service's published terms and hands them to the
device unchanged: the model, the disclosure, the rate with its version, the longest call the service
authorises and whether an operator has it open. Reading them creates nothing on either side.

A start for a managed call (`voice.start`) names the version of the rate the person was shown, and
the host passes it on as the service's `expectedRateVersion`. The service compares it with the rate
it would charge now. When the two differ it refuses before a new call is held, and the host answers
`rate_changed` with the rate as it is now; no voice session and no grant are written for that start.

A client that holds the figures behind the version also sends them as the service's `acceptedRate`:
the price per second, the minimum seconds and the currency of the quote the person was shown. The
service then compares those figures too, so a price, a minimum or a currency that differs is refused
the same way, as `rate_changed` with the rate as it is now, before a new call is held. A start without
the member is compared on the version alone. A start that repeats the offer of a running call is
compared with that call instead: the version and the figures with the ones it recorded, and the
currency with the service's own. A difference is `rate_changed` that names that call, whose own hold
stands. A match gets that call with its first duration, so the figures bind its rate and not its
duration or its hold. A service that predates the member refuses the whole request as malformed,
and a client does not send that start again without the figures. The host's own `voice.start`
carries the version only, so a call started through the device path binds the version and not the
figures; nothing here shows that the figures bind that path.

## The account token

Brokering a managed call spends an account's balance, so the host presents the account token of an
account an operator signed in on it. `kr account sign-in` asks the control daemon, which listens on
the loopback address the desktop client is registered with, `127.0.0.1:8765`, while a browser signs
in; the daemon exchanges the answer with the service and keeps the account in the host's secret
store, `kr account show` says where that stands and `kr account sign-out` ends it. Only the daemon holds it, because its refresh
token rotates on every use and a second holder would end the sign-in. The setup is in
[Account sign-in](../host/README.md#account-sign-in).

The value is never printed: not by either command, not in a refusal, not in a log. It lives in a
type with no display, and the one place it is read is the authorisation header of the request it
authorises. The access token lasts ten minutes. The daemon refreshes it when a call, the storage
carrier or `kr doctor` needs one and the one it holds is about to end, never before, so a host that
does none of them spends no refresh token. The browser signs in at the managed account service, and
its code is redeemable there alone, so a token is presented only to a voice broker that is that
service; a host whose configuration names another broker presents none to it. A token issued without
the `voice` scope is refused before any request carries it. A call closes under the account it
started under, so a sign-in is refused while a call is open. A call whose phone is lost never stops
it: when a sign-in or a sign-out next asks, the host ends the record of a call that is past its
deadline or that the service says it no longer holds, as a stop would. When the service ends the
sign-in, the host shows it as ended, and a call that needs a token is refused with a message that
says to sign in again.

A host with no account signed in and a host with no provider attached are both complete hosts.
They start no managed call, and nothing else on them depends on one: sessions, agents and their questions work as
they do without voice. The coordinator takes its provider through a seam, so a provider of a
person's own can stand where the managed one does, and this daemon attaches only the managed one.
