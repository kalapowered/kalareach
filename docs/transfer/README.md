# Transfer reference

How bytes get into and out of an execution environment, what a completed attachment is, and what an
adapter or a client can build on top. The code is `crates/kr-transfer`, hosted by the control daemon
in `crates/kr-controller/src/transfer.rs`; the wire types are `kr_protocol::transfer`.

One service does this for everybody. The command line, the desktop and mobile applications, an
adapter that needs a staged image, and anything else that speaks the protocol are all callers. There
is no graphical half.

```text
upload.begin ─▶ upload.chunk ─▶ upload.finish ─▶ attachment handle
       │             │               │                  │
       │             │               │                  ├─▶ agent.draft.add_attachment
       │             │               │                  │     then agent.prompt.submit
       │             │               │                  └─▶ download.begin ─▶ download.chunk
       └─────────────┴── upload.status ─── resume, or resolve a lost reply
```

There are four stages and four records: transfer moves bytes, storage publishes them as an
attachment, insertion offers that attachment to an agent through its adapter, and submission is a
further action again. A failed insertion loses none of the three stages before it.

## The seven methods

| Method | Effect | What it does |
| --- | --- | --- |
| `upload.begin` | write | Reserves the declared size and returns the upload identity, the chunk layout, an empty received-chunk bitmap and an expiry |
| `upload.status` | read | Reports verified chunk status, and the published handle once there is one |
| `upload.chunk` | write | Accepts one chunk with its index, exact length and digest |
| `upload.finish` | write | Verifies the whole-file digest and size, then publishes the handle |
| `upload.cancel` | write | Cancels an unfinished upload and releases its reservation |
| `download.begin` | read | Opens an immutable source or stages a bounded immutable snapshot, and describes its chunks |
| `download.chunk` | read | Reads one chunk of that same snapshot, rechecking read authority first |

`draft.create`, `draft.update` and `agent.draft.add_attachment` are in the same method group and the
same service. `agent.prompt.submit` is not: submission goes to the worker that owns the session,
through the daemon when the prompt names a draft.

Every one of these returns an opaque identifier. None of them returns a client-supplied absolute
host path, and none accepts one.

## Limits

These are configurable resource limits, not subscription restrictions. A self-hosted owner changes
them; nothing in the protocol depends on the defaults.

| Limit | Default | Where it lives |
| --- | --- | --- |
| chunk size | 1 MiB | `kr_protocol::limits::UPLOAD_CHUNK_LEN`, fixed by the wire contract |
| one file | 2 GiB | `max_file_len`, per environment |
| staged bytes | 8 GiB | `max_staged_len`, per environment |
| concurrent transfers | 2 | `max_concurrent_transfers`, per authenticated principal |
| unfinished upload | 24 hours | `UNFINISHED_UPLOAD_LIFETIME` |
| unused attachment | 7 days | `UNUSED_ATTACHMENT_LIFETIME` |
| download snapshot | 24 hours | `DOWNLOAD_SNAPSHOT_LIFETIME` |
| one reply | 768 KiB encoded | `MAX_TRANSFER_RESULT_BYTES`, checked on `draft.create`, `draft.update`, `agent.draft.add_attachment`, the claim and the report of an insertion and the draft read, before each commits |
| one insertion report | 512 bytes | `MAX_INSERTION_REPORT_BYTES`, on the evidence or the reason a worker reports; a longer text is cut at a character boundary |

A submitted attachment follows the session’s retention rules. Normally an unused attachment
expires after seven days. Whenever the host submits a new prompt that names a draft for execution
(both queued and unqueued prompts), the host records the submission of that draft before sending
the new prompt to the worker for execution. In the case that the connection to the worker fails,
or the worker rejects the prompt, the files are still attached to the session since the host has
already committed the new record.

Neither the present duplex connection nor the current channel accepts a prompt that names a
draft. The prompt may be recorded on the host and its files retained before that refusal.
Neither connection delivers the files or the prompt to the agent this way. The draft may not be
discarded once the host records the prompt.

When the daemon receives a prompt naming a draft, it first checks the caller’s authority and
looks for a retained receipt. In the case of a local client, it queries the worker with an
admission deadline of zero, so that the worker can consult its own records without starting an
action. In the case of a paired client, it checks the routing for the action and, if the route
names a worker, queries that worker for a retained result. The current worker only accepts a
prompt containing a draft for execution via the daemon.

When the transfer service receives a request to record a draft prompt, it compares the draft’s
content revision with the expected revision (`expected.draft_revision`) in the same transaction
that records the prompt and its submitted attachments. If the revision has changed then the
transfer service rejects the request (`DRAFT_CONFLICT`) without writing a prompt record or file
marker or updating the retention of any files. If the request is rejected then the controller
does not submit the prompt for execution.

An older worker could receive a prompt naming a draft without passing through the daemon. After a
host update, the sweep treats files as submitted if they are attached to any sessions that the
host was already aware of that are still subject to retention. The host records that the files
are attached to the sessions (and ceases checking the sessions) when none of the sessions can
have a running worker. Files not attached to any such sessions stay on the seven-day expiry
schedule. The host cannot tell whether they were submitted to the old worker.

A local prompt for a session that has closed is refused as `SESSION_CLOSED` from
its closure record, a first prompt that waited for the worker included; an exact repeat the worker
can answer gets its receipt. A
prompt containing only prompt text, and therefore having no draft name, may be served to the worker on its
own socket. A draft is sent to one session, and an attachment belongs to one. The
attachments the draft holds, and any it gets later, can only be held by the session it was sent to.
An attachment uploaded without a session takes that session. A prompt that names a draft for another
session, or a draft that holds an attachment belonging to another session, is refused before
anything is sent. So is a prompt for one application when the draft was written for another: it is
refused as `DRAFT_CONFLICT`, the draft is left as it was and nothing is recorded. A draft that names
no application can be sent to any. A draft that names an application keeps the binding revision
that its `draft.create` was made under, and it is sent only under that revision. A prompt that names
another revision, higher or lower, is refused as `DRAFT_CONFLICT`; the draft is left as it was and
nothing is recorded. The revision advances when the application's upstream owner or selected thread
changes, so a draft written for an earlier conversation is not sent into the one that is open now,
and the person writes a new draft for it.

The draft’s content revision advances when the text is edited (`draft.update`) or a file is added
to it (`agent.draft.add_attachment`). If the draft is for an application, the draft keeps the
binding revision from when it was created. If an earlier build omitted that binding revision from
the stored draft, or if the host computer cannot read it, the host computer rejects the prompt
(`DRAFT_CONFLICT`). The worker also compares the binding revision in the prompt with the current
binding.

A prompt the worker takes and then
refuses was still sent to its session, so the
attachments stay with it. A prompt made under an identifier already used for another prompt is
refused before the draft is recorded. The host tells the service which sessions its retention still
covers; the service never guesses.

The sweep works by first reading the published attachments. It then asks the archive which of the
sessions that the submitted ones name still keep what was submitted to them, so the answer is taken
after the attachments were read, and every session they name was already known to the host when it
answered. An attachment submitted to a session that the question did not name is not judged by the
answer, and it waits for the next sweep. A session is considered to be covered if there exists a
reservation or worker for that session in the session registry in any phase (even failed or closed
phases) or if there exists any kind of record of it in the archive (summary, closure record,
receipt, retained output, or a journal or spool the archive cannot read). If the archive is unable
to complete its scan of the sessions then the sweep will not expire anything. This is because the
sweep takes it that if a session is not found then it has come to an end and so its attachments
should be removed. Declining to delete is the answer that cannot lose a file.

The environment's staged total counts three things together: receiving uploads at their declared
size, published attachments still on disk, and open download snapshots. A snapshot is storage this
environment spent, so it is charged like everything else. Reading a published attachment in place
charges nothing, because those bytes are already counted against the attachment that holds them.

A byte quota is `QUOTA_EXCEEDED`, which nothing retries into. The concurrency ceiling is
`RESOURCE_UNAVAILABLE`, because it clears when one of the caller's own transfers finishes.

A paired device is shown only what its own principal holds. The `upload.begin` answer reports the
bytes that principal has staged, this reservation included, and a retained copy of the answer reports
the same. A byte quota refused to a device names the environment's limit and the size the upload
declares, and never the total another principal holds. The person at this machine is told the
environment's total.

The ceiling counts per authenticated principal, which is what identifies a device to this host: a
paired device's actor is that device, and a local caller's actor is the operating-system user. The
`device_id` a request carries is recorded as metadata and confers nothing, because a caller that
could change it per request would give itself another allowance.

A paired device's open drafts are bounded as well, at 64 for each device. A draft is open until a
prompt sends it to a session, the session it targets closes, the agent has taken every file bound to
it (all of its attachments are `accepted_by_agent`, and there is at least one), or the device ends
it with `draft.discard`; a draft no longer open takes no place. A draft with an attachment
`inserting` or `unknown` goes on counting, because a retry or a report may still come for it. A draft
that stopped counting because the agent took its files counts again when another file is bound to it,
so `agent.draft.add_attachment` is asked the bound as a create is: it is refused when the device
already holds the bound and the binding would bring such a draft back, and a binding to a draft that
already counts is not asked. `draft.create` counts the device's open drafts and
writes the new one in one transaction under the journal's write lock, so two creates that each find
one place left cannot both take it, and it asks the host's admission again before it counts, so a
device whose authority has gone is never told how many it holds. Past the bound the refusal is
`QUOTA_EXCEEDED`, with the bound and the ways a place is freed in its message. A refused create or
binding leaves no draft change, and the service
writes no record of it. The host keeps the refusal in the transfer journal as that action's outcome,
as it does any other refusal of the service, so the same action asked again is given the same
refusal even when a place is free, and a device that has freed a place takes a new action for its
new attempt. The person at this machine is held to no bound, and nothing a device sends changes it:
the number is a constant of the host that an owner cannot change.

A paired device's staged uploads are bounded too, at 1,024 for each device. An upload is staged from
`upload.begin` until it ends: while it receives chunks, while it is published, and until the
attachment it made expires, which an unused file does after seven days. An attachment that a prompt
has sent to a session follows that session's retention instead and stops counting, as a sent draft
does. `upload.begin` counts the device's staged uploads under the journal's lock, beside the
concurrency ceiling. Past the bound the refusal is `QUOTA_EXCEEDED`, with the bound in its message
and the ways to free a place: cancel an upload that is still receiving, send the files that wait to
a session, or let an unused file expire. A published upload cannot be cancelled. The environment's
staged bytes already bound the bytes, so this count bounds what they do not: the rows, and the files
of no bytes. The host keeps the refusal as that action's outcome, as it keeps any refusal of the
service. The person at this machine is held to no bound; the number is a constant of the host that
an owner cannot change.

Sent and orphaned drafts stay in the journal, and each `draft.update` adds a row to the journal's
events, which nothing removes, and a receipt that holds the updated draft until the de-duplication
window ends. A draft that names no session is freed by a prompt that sends it, by the agent taking
its files, or by `draft.discard`.

Bytes stay charged until the payload they name is actually gone. Closing an upload's row marks it
for cleanup and keeps its reservation; removing the file releases it. A removal that fails, or a
daemon that dies between the two, leaves the row marked and the bytes charged, and the next
recovery pass retries it. That is why a staged total can include a cancelled upload for a moment,
and why it can never omit a file that still exists.

## Which stream a chunk travels on

A 1 MiB chunk does not fit a control frame. Section 23 gives it its own stream kind with its own
bound, 1 MiB of chunk data plus at most 4 KiB of metadata and framing, and says outright that the
larger bound cannot be selected on a control stream. So chunks have their own stream on both
transports.

On the network transport it is a data stream whose header declares `attachment_chunks` and names the
transfer, validated against the established control connection. On a local endpoint there are no
streams to multiplex, so the daemon listens on a second endpoint beside its control endpoint and
frames that connection at the attachment bound. The handshake, the peer-credential
authentication and the action windows are the control connection's, unchanged. The frame bound is
the only difference, and it is why the endpoint exists at all.

A paired device begins, finishes and cancels an upload and reads its status on its control stream,
and only the chunks travel on a data stream. An exact repeat of `upload.finish` or `upload.cancel` on
a replacement connection is settled from the action's claim: an open claim is finished, and a
settled one gives back its answer. An exact repeat of a chunk is not settled there: one that was
committed is answered from its record, and one with no record is refused. The host tells the device
the outcome is unknown, and the device reads `upload.status` and sends the chunks that are not
staged as new actions.

On the network transport a host takes a paired device's chunks on a data stream of that kind for
the device's own uploads only, keeps one live stream for each transfer, and answers each chunk on
the stream it came on. A header the host
refuses (an environment that is not its own, an upload the device does not hold or that is no
longer receiving, a device that may not send to the upload, a connection whose authority has gone)
resets the stream, and the device sees a reset and no answer. A request or mutation the stream may
not carry is answered with its refusal, and the stream ends after the answer; any other frame ends
it with no answer. A newer stream for a transfer
replaces the older, which is reset, so a device sends a transfer's chunks on one stream at a time.
A device holds at most 64 connections to a host. At the first above that the host closes a connection of the device only if it has been silent for more than 15 seconds, the one silent the longest, and when none has been it refuses the new connection for now and the device asks again by itself. The host's
document gives the order of the checks.

| Endpoint | Unix | Windows | Carries |
| --- | --- | --- | --- |
| clients | `<runtime>/<prefix>/c.sock` | `kalareach-<uid>-<prefix>-c` | every method whose frames fit 1 MiB |
| attachment chunks | `<runtime>/<prefix>/t.sock` | `kalareach-<uid>-<prefix>-t` | `upload.chunk` and `download.chunk` |

What travels is the same `ControlFrame` union both transports carry, so a chunk is an ordinary
mutation with an ordinary action window and an ordinary response. That is what keeps `upload.chunk`
inside the host's admission path rather than beside it. `kr_transfer::chunks::ChunkChannel` is the
client half; it replaces the window whenever the host renews one, so a long chunk sequence never has
to think about freshness.

The two endpoints carry disjoint sets of methods, and a caller that uses the wrong one is refused.
Without that the larger bound would also admit an oversized ordinary request that the control
endpoint would have refused, which would make the second endpoint a second admission rather than the
same admission at a second frame size.

Whoever runs the daemon binds both endpoints and owns the tasks that serve them. A listener has to
be released before the next daemon binds the same address, and only the owner of the task holding it
can release it at a known moment: an in-process restart releases both and binds them again, which
is what the restart test does.

### Asking a host which streams it takes

`transfer.streams` is a read that only a host serving the form lists. A paired device asks it before
it begins an upload, with no parameters and no right, and the host answers with the stream kinds it
takes from a device: `attachment_chunks`. A host that does not list the method answers
`PERMISSION_DENIED` with `METHOD_NOT_AVAILABLE`, and a device that reads that does not begin an
upload there, since no reservation could be filled. The answer says which streams a connection may
open, not what the device may do on one: the host decides the device's rights when the stream is
opened.

### Listing a session's images

`session.images` is a read that only a paired device makes. Its parameters name the session and,
for every page after the first, the cursor the page before it returned (`after`). The device must
hold `session.view` and `files.read` over that session, and the host decides both again on every
page, under the grant the device acts with.

The answer is a page of `images`, newest first, and `next`, the cursor of the page after it or
null when there is none. Each image is an attachment handle with its host-made thumbnail and
`sent_at_ms`, the moment of the first prompt marker the host stored for the file in that session.
A prompt that left no marker, because it was recorded before the host kept markers or because its
marker could not be written, does not count; a later prompt that carried the file can give the
moment. Images are ordered by `sent_at_ms` and then by transfer, descending. A page holds as many
images as fit in the host's result bound of 768 KiB, so no count is promised.

A session with no image answers an empty page and no cursor. That is a success, not a refusal. A
cursor is a position and never a right: a cursor taken from another session's list discloses
nothing. The list does not serve the original files.

A grant whose history has no lower bound reaches no attachment, and the host refuses the list to
its device as `PERMISSION_DENIED`. With a bound, an image sent before it is not listed and one sent
at it is. The list starts after the moment privacy mode last took effect, so an image sent at that
moment is not listed, and it holds only images sent under the privacy state that stands now. Turning privacy mode on or off
therefore hides every image sent before the change. The files and their records stay as they were.
While privacy mode is on, the list is refused as `RESOURCE_UNAVAILABLE`.

The host looks at the session in its registry before it reads the list and again after reading it.
A session that has closed is refused as `SESSION_CLOSED`, and one the host does not run as
`UNKNOWN_SESSION`. A session that closes before the second look gets no page. The second look is the host's last
check of the session, so a session that closes after it, while the answer is written, still gets
the page that was read. Between the read and the write of the answer, a change of privacy mode
makes the host send `RESOURCE_UNAVAILABLE` in place of the page, and a refusal that the authority
feed raises in that time makes it send that refusal instead. If a grant the device acts under is
revoked in that time, or the device's registration is withdrawn, the host closes the connection and
sends nothing.

## Storage layout

```text
<state>/environments/<prefix>/transfers/
  transfers.sqlite
  <32 random hexadecimal characters>/
    incomplete/   uploads still receiving chunks
    complete/     verified, published attachments
    snapshots/    immutable download snapshots
```

The staging directory is 0700 on Unix. On Windows it is created with a protected access-control list
holding one entry for the object's owner and one inherit-only entry that becomes an owner entry on
everything created beneath it, so inheritance from the user profile cannot widen it.

Incomplete files live in a different directory from completed ones. Nothing can read a partially
written payload as though it were an attachment, because a published handle names a file in the
completed area.

Payload files are created exclusively, without following links, mode 0600, and never with an
executable bit. The storage name comes from the transfer identifier in hexadecimal, plus at most a
validated extension taken from the original filename.

The extension rule is an allowlist, not a denylist. Section 14 permits a validated extension to be
retained for an agent that requires one, and the allowed set is the media, document, audio, video
and archive types an attachment is; the list is `PERMITTED_EXTENSIONS` in `staging.rs`. Anything
outside it keeps the bare identifier with no extension at all, which executes nothing on any
platform. Asking instead which extensions Windows can execute would be a list nobody can close.

Everything else about the client's name is metadata. Separators, traversal segments, reserved
device names and stream separators never reach the storage path.

The random directory name is not a secret and nothing depends on it staying unknown. It is there so
two installations, or an installation and a restored backup, never collide on a payload name, and so
a path guessed from a transfer identifier alone names nothing. What makes a staging area *this*
environment's is the object rather than the name: its stable filesystem identity is recorded the
first time it is opened, and a directory replaced at the same name afterwards is refused. A device
number names one mounting of a filesystem, so the same directory under another number, on the
filesystem of the directory above it, is still the recorded one.

## The journal, and what makes a transfer resumable

`transfers.sqlite` uses write-ahead logging mode with full synchronisation.
Every state change commits together with the outbox row that announces it, except the end
of a draft by `draft.discard`, which the action's own record traces.

| Table | What it holds |
| --- | --- |
| `uploads` | one row per upload: the declaration, the reservation, the state, the verified digest, the payload's filesystem identity, whether a payload still has to be removed, and the preview |
| `chunks` | the per-chunk journal: index, exact length, digest and when it was written |
| `snapshots`, `snapshot_chunks` | download snapshots, their chunk layout and the source facts they were taken against |
| `scopes` | registered read scopes, with the stable filesystem identity each one was recorded for |
| `drafts`, `draft_attachments` | drafts, the attachments bound to them and what became of each offer |
| `ended_sessions` | the sessions whose workers have ended, which a draft, a binding or a prompt for one of them is refused against |
| `grants` | narrow read grants over one attachment each |
| `actions` | retained mutation outcomes, keyed by actor and action identifier |
| `paste_settlements` | The claim and result for `input.paste_path`, keyed by actor and action identifier. |
| `events`, `cursors` | the outbox and its consumers' positions |

A new journal starts at schema version 8. The step from version 4 adds the two columns that record who
claimed a binding and the read grant of that claim. An older build that doesn't know about the
`inserting` and `unknown` states will refuse to accept a version-5 journal. A journal that still
holds sessions of an earlier build keeps its older version until they are settled. It has the
columns all the same, and no claim is made in it. No draft that names an application is made in it
either: a build before this one keeps no binding revision for a draft and records a prompt that
names it under whichever revision the prompt is made under, and such a build can read the journal
until those sessions have ended, so the create is refused until they have.

The daemon will upgrade a v5 or v7 journal to v8 by creating the `paste_settlements` table (if
necessary), adding any missing columns, and updating the version. Pasting from file paths is still
not enabled for any product.

For a successful paste when the result is visible, `open_request` records whether there was an open
agent request. The `draft_attachments` table records the draft revision at which the file was bound
as `binding_occurrence`. Each claim in `paste_settlements` records that same value and the draft
revision that the user was shown as `shown_revision`. These columns will be `NULL` for rows which
existed before the daemon added these columns. The user's choice of binding cannot be recovered
from the position of the file in the list.

The binding revision a draft that names an application was written under is not in the journal. It
is kept in `draft-revisions.sqlite3`, beside the journal, a store of its own at schema version 1
whose one table has a row for each such draft. A row is bound to its draft by the draft's
identifier, the application it names and the time it was made: a row that does not match all
three gives no revision, and neither does a store that cannot be read, and a draft with no
revision is not sent. A create writes the revision first and then the draft, and a create whose
revision cannot be written is refused and writes nothing. A row whose draft was ended, or whose
create failed, is deleted when the journal is next opened.

Which files a prompt carried to a session is kept in `prompt-markers.sqlite3`, beside the journal, a
store of its own at schema version 1. A prompt that names a draft writes one marker for each file
the draft holds that is not failed. A marker records the draft, the session, the prompt's moment and
the privacy generation the prompt was admitted under, read before any wait of this dispatch. The
markers are written in one transaction after the journal records the prompt. A marker that cannot be
written does not fail the prompt, and a file with no marker gets its first one from the next
successful record of a draft that names it. A marker is never replaced, so the first marker of a
file stands, and a read of the store judges a file by it.

A daemon that starts over a privacy record that cannot vouch for the moment privacy mode last took
effect, at a generation above nought, raises the store's restart fence to the highest sequence
number the store has given. The fence stands for that start and every later one: a read of the store
withholds a file whose first marker is at or below it, whatever the later readings say. A marker
written after the start is above the fence until the next such start. The fence is also raised when
the restored generation is below the highest generation among the markers above it, which a privacy
record that was lost or put back shows. A raise that cannot be committed closes the store for that
boot: prompts are still recorded, and no marker is read or written.

The fence does not cover these cases:

- After a raise that did not commit, a later start that is not restart-bound, over a record whose
  generation is not below a marker's, raises nothing, so the markers that the failed raise should
  have fenced stay above the fence.
- A store that is closed when the daemon opens it raises nothing at that start.
- A restart-bound start of a release that has no store of prompt markers, after a rollback, raises
  nothing.
- A store file that is removed or put back from an older copy holds an older fence and sequence,
  which is outside the store's contract.
- A privacy record that is lost is seen only through a marker above the fence whose generation is
  higher than the restored one.

At schema version 6 an earlier build stored the binding revision of a draft that names an
application in the `agent_binding_revision` column in `drafts`. That column is not present in new
journals. If the journal was migrated, it will remain, but readers at schema v5 will ignore it.

When opening a v6 journal, this version of the daemon will first store the agent binding revisions
stored in that journal to `draft-revisions.sqlite3` in a single transaction, and then update the
version of the journal to 8. If the daemon exits between these two events, it will store the same
records again the next time it starts. If it fails to store the agent binding revisions, it will
leave the journal at version 6 and refuse to start. `kr host rollback` can be used to roll back to
a version that uses journal schema v6.

When rolling back to a version that lists this journal but only reads versions below version 7,
`kr host rollback` will update the version of a v7 journal to 5 without otherwise modifying it
before examining data stores. The rows in `paste_settlements` will be ignored by readers at version
5, and this version can read them again after it opens the journal. A v8 journal, which also holds
the columns of an offered file's snapshot, is not changed: no step goes back from it, and the
rollback is refused for it.

When rolling back to a version that lists this journal but only reads versions below version 6,
`kr host rollback` will additionally store the agent binding revisions stored in each v6 journal
before updating the version of that journal to 5. It will leave a v6 journal at version 6 if
rolling back to a version that reads versions up to and including version 6. The migration and
rollback procedures for journal schema v6 should be retained as long as there is a supported
upgrade path that starts from version 6.

When a rollback goes to a release that reads the transfers journal below version 6 and keeps no
binding revision for a draft, that release records a prompt that names a draft written for an
application under the binding revision in force at the prompt, not the one the draft was written
under. No release carries the text of a draft to an agent on such a prompt, so what it makes is a
record, not a delivery. The rollback ends no draft and says so. A release that reads the journal at
version 6 refuses a draft that holds no revision, so the rollback says nothing of this for it. When
the host is updated again, this build reads that record as a draft sent to that session: the draft
is kept as the record of what the session was sent, a prompt that names it under any revision but
its own is refused, and its attachments follow the session's retention. The record is not repaired.

The order the rows are written in is what makes a resume possible.

An upload row exists before a single byte is accepted, with its declared size already charged against
the environment's budget. A chunk row is written after its bytes are on disk and flushed, because a
row with no bytes behind it would let a later verification trust a hole; bytes with no row are simply
sent again, which costs one chunk.

Publication is two commits with a recoverable state between them, and the identity of the verified
object is what ties them together. The row moves to `publishing` carrying the device and inode (or
volume serial and file index) of the file the verification was made against, then the file is
renamed, then the row moves to `published`.

A daemon that dies in the middle finds the `publishing` row and resolves it by asking which name
holds *that exact object*: the published name means the rename landed and only the row was behind,
and the incomplete name means it did not and the verified bytes are still there to move.

Identity is the first question and not the last one. It is cheap, and it settles which of the two
names to look at, but it says only that the filesystem did not give this object a new identifier.
A payload rewritten where it lies keeps its identity, and a filesystem that hands a new file the
identifier a removal has just freed gives a replacement the same one. So the object is read back
and its digest compared with the one the verification recorded, and *that* is what decides. Bytes
that are not the verified bytes invalidate the upload: `invalidated`, the reason recorded on the
row, both payload names removed and the reservation released. The identifier is spent and a new
upload is required.

A row whose object is in neither place is invalidated the same way, because a handle whose file is
gone is not a handle. Both of those leave the row terminal, so one payload nothing can vouch for
does not stop the pass: the publications behind it are resolved in the same pass rather than
waiting for a start that would find the same payload again. What is reported instead of being read
as an answer about the payload is a failure that is not one: the journal, the storage, or the
staging directory no longer being the directory the service opened. Those stop the pass, because
none of them says what the staging area holds.

The directory that names a payload is flushed before the record that depends on it commits: after a
`create`, after the rename that publishes, and after each directory of the staging tree is created.
Without that a power loss could leave SQLite saying `published` while the rename was still only in
the page cache. The flush opens the directory a second time from the handle this service holds,
never through its name. On Unix that second descriptor is opened for reading, because the handle
held may be a reference to the directory rather than a file description, which is what Linux gives
for an ordinary directory open and refuses to flush. Windows flushes a directory only through a
handle that may add to it, so there the second handle holds the right to add a file for a payload's
name, and the right to add a directory for a staging directory's.

A retried `upload.finish` resolves a `publishing` row the same way, so a caller does not have to
wait for the next start to learn what happened.

Cleanup is owned by the row, not by the caller that happened to close it. Closing an upload or a
snapshot marks it as still holding a payload, and the reservation is released only when the file is
actually gone. A removal that fails leaves the mark and the charge in place, and the next pass tries
again: a removal failure never turns into forgotten bytes.

Recovery at startup does four jobs, all idempotent. It resolves every interrupted publication as
above. It settles each open action claim from the state its transfer ended in, a cancellation's once
its payload is gone, so an exact repeat of an `upload.finish` or an `upload.cancel` whose first
attempt was interrupted is answered with what that attempt came to. It retries every payload whose
row says the bytes are still there. And it reconciles the three staging areas against the journal:
every payload name is derived from a transfer identifier, so a name no live row accounts for is a
file an interrupted `upload.begin` created before its row existed, and it is removed. The hourly
sweep runs the same retry and settles open claims the same way, so a removal that failed once does
not wait for the next start.

That is what makes the ownership contract true rather than merely stated. A worker's death
invalidates an insertion; it does not change the identity of a file this service already verified.

Every state change commits an outbox row with it, including the submission that moves an attachment
onto its session's retention. Consumers keep their own cursor in `cursors`.

## Integrity

Every chunk carries its index, its exact length and the SHA-256 digest of exactly those bytes.
Three rules follow.

Bytes that do not match their own descriptor are refused, and the upload survives. A transmission
fault is the caller's to retry.

A duplicate that matches what was recorded is acknowledged, and nothing is rewritten.

If a duplicate chunk is received which conflicts with the existing data, the upload will be
invalidated because it is impossible to know for sure what bytes are intended to be at the claimed
position. A new identifier must be provided instead. The refusal is recorded under the chunk's
action in the same transaction that invalidates the upload, so a repeat of that action, for as long
as the host keeps the record of actions, is answered with the same `ATTACHMENT_INTEGRITY` refusal
and not with the answer for an upload that has ended.

`upload.finish` then reads the whole staged file back through its own handle and compares the digest
and the size against what `upload.begin` recorded. A mismatch invalidates the upload with
`ATTACHMENT_INTEGRITY`. This is also the check that catches another process under the same account
writing to the staged file, which the authority model does not exclude.

A `upload.finish` whose declared size or digest differs from the one `upload.begin` recorded is
`SOURCE_CHANGED`. A changed source needs a new upload identifier: the reservation, the layout and
every chunk already accepted belong to the first declaration.

A lost reply to `upload.finish` is resolved two ways, both of which return the same handle and
neither of which produces a second file. `upload.status` reports the published handle. Repeating the
same action identifier returns the retained outcome, and the retained record is consulted before the
freshness window is, because a retry carries the window it was first admitted under and the
connection now holds a newer one. The same identifier with a different payload is `ID_CONFLICT`.

## Filesystem authority

Section 14 paragraph 5 asks for opened directory and object handles rather than validated path
strings, and that is what `AuthorisedDirectory` is: an open directory descriptor, with every
descendant opened relative to it, one component at a time.

The no-escape policy is qualified as follows:

- A name is relative in this crate's accepted form. No root, no drive prefix, no `..`, no `.`, no
  empty component, no NUL or other control byte, no separator other than `/`, none of the
  characters Windows refuses in a filename (`< > " | ? *`), no trailing dot or space on a
  component, no alternate-data-stream colon, and no Windows reserved device name. The device-name
  comparison drops everything from the first dot, trims surrounding space and folds the superscript
  digits Windows folds, so `NUL .txt` and `COM¹` are refused too. The same rules apply on every
  platform, so a name one host accepts is a name every host accepts.
- **Every** open is made against the authorised directory's own handle with the accumulated path,
  never against the previous component's handle. That is what keeps the boundary the platform
  enforces the authorised directory rather than whatever the walk last reached: a directory moved
  out of the tree between two components makes the next open fail, because the accumulated path no
  longer resolves beneath the root.
- Each prefix is opened with the no-follow open before the object itself is. A component that is a
  symbolic link or a reparse point at the moment it is resolved fails the lookup instead of
  redirecting it, whether it points inside the tree or out of it.
- After the open, the object's stable filesystem identity, device and inode on Unix or volume serial
  and file index on Windows, is read back through the handle and checked against the policy the
  caller asked for. A payload file this host created must have exactly one name; a file the host only
  reads may have more, because a hard link is a name inside the directory rather than a path that
  leaves it.
- A directory handle's identity is recorded when it is opened. A scope reopened after a restart is
  refused unless it finds the same object, so a rename, a case alias or a replacement directory at
  the same path does not extend the grant to an unrelated tree. The inode says which directory it is
  and the record names its filesystem: one that reports an identity is refused when it differs, and
  the same under another device number is the same object, so the record takes the number. The
  handle is the authority; the recorded path is for diagnostics and for reopening.
- An environment identity travels with every handle. A handle from one environment is never accepted
  by another, which is how a Windows path and a WSL path stay separate rather than aliasing.

`cap-std` 4.0.3 owns the three platform implementations: `openat2` with `RESOLVE_BENEATH` on Linux,
which resolves a whole accumulated path in one syscall, component-wise `openat` with `O_NOFOLLOW`
beneath the same start directory on other Unix systems, and relative `NtCreateFile` opens on
Windows. This crate is the policy, not the syscalls.

There is one thing the delegation does not cover. `cap-std`'s Windows no-follow test recognises
name-surrogate reparse tags, which covers junctions and symbolic links and not every reparse point,
so this crate reads `FILE_ATTRIBUTE_REPARSE_POINT` from each opened handle itself and refuses any
tag.

An open is non-blocking on Unix, so a name replaced with a named pipe cannot hold the service open
waiting for a writer. The handle's own metadata then decides whether it is a regular file.

The service's own directories are owner-only, and that is checked on every open rather than assumed
from the create. On Unix the check is the owner and the mode read from the opened handle. Windows
has no mode bits, so the equivalent is the access-control list: the staging directory is created
with a protected list naming its owner, and every open reads the list back and refuses one that
names any account except the directory's owner, the local system and the administrators group, or
that carries an entry this host cannot evaluate. The staging directory is additionally required to
hold a *protected* list, which is what stops the user profile above it from propagating an entry
into it; the directories beneath it inherit their owner entry from it by design, so their lists are
checked for the accounts they name.

### What a Windows access-control list says, and what a replacement does with it

Every Windows object carries a discretionary access-control list, so "carries a list" cannot mean
what it means on Unix. A reading taken from an opened handle records three things: the account the
object belongs to, whether the list is **protected** against the directory above it, and each
entry's kind, inheritance flags, rights and account, with the entries the object holds itself kept
apart from the entries it inherits. Neither part is ever dropped: an object with no entry of its
own still reports what it inherits. Both the read and the write name the handle rather than a path.

An entry whose terms are not its kind, its flags, its rights and its account refuses the whole
reading, wherever it sits. A callback or a conditional entry decides access on something this host
does not read, and a reading that recorded one without it would say the same thing about two
objects protected differently; a destination carrying one is left exactly as it is.

The division decides what a replacement writes. A copy staged beside a destination is created in
the same directory, so it receives the same inherited entries by itself; what has to be written is
what the destination holds of its own. An object counts as carrying protection when its list is
protected or holds at least one entry of its own, and nothing else: a list that is entirely the
directory's doing is one the copy already has. A destination whose list is protected keeps its
protection and acquires none of the directory's inheritable entries. A destination with an entry of
its own inside a directory that grants something different publishes with its own.

Two lists are compared by what they say rather than by their bytes, because a security descriptor
has no canonical layout. Equal means the same protection flag and the same entries of the object's
own, compared one by one **in the order the platform holds them**, with accounts compared by
identity rather than by their text. Order is part of what a list says: the platform stops at the
first entry that decides the access being asked for, so a denial before an allowance is not the
same list as a denial after it. A changed right, a changed account, a dropped or added entry, an
allowance turned into a denial, a changed inheritance flag, a pair of entries exchanged and a lost
protection flag are each a different list.

What an object inherits is outside that comparison, and is what a replacement leaves to the
directory. Those entries belong to the directory the destination and its copy are both in, which
gives the same ones to every object created there, so the copy already holds the directory's
current entries; writing the destination's would put a second copy of them on the published file.
Where the two differ, the published file carries what the directory says today rather than what the
destination picked up wherever it was made.

On Windows this host states five things rather than hiding them. An audit list is not carried:
reading one needs `SeSecurityPrivilege`, which this service neither holds nor asks for, so a read
asks for the owner and the discretionary list alone. Giving an object to another account needs
`SeRestorePrivilege`, which it does not hold either, so a destination belonging to another account
is left exactly as it was. An object reporting no list at all grants every account full access, and
that is not something a replacement can reproduce by writing entries, so such a destination is left
alone. A read-only destination is left alone as well: the platform will not let a rename replace
one, and a copy staged beside it could not be removed again if anything later refused, which would
leave the staging name occupied and block the next attempt. And a copy is created asking for the
right to write its list and to decide which account it belongs to; the second is the one a file's
own account does not carry by itself, so where the directory refuses it the copy is created asking
only for the first rather than not created at all, and a destination whose account it then cannot
reproduce is left exactly as it was.

`fixtures/transfer/no-escape.json` is the policy in one document: the names the validator accepts and
refuses, the tree a lookup runs against, and what each lookup must do. Every platform's cases are in
the one fixture and `crates/kr-transfer/tests/authority.rs` runs whichever belong to the platform it
is on, building each object the lookups need. An object the host makes only for an account holding a
privilege this one does not, a symbolic link on Windows among them, is named as the prerequisite it
is, and each lookup that needed it is reported as not exercised rather than counted as passed;
anything else that cannot be built fails the run. What a replacement carries across on Windows,
through the destination's handle and the copy's own, is proved beside it in the same suite.

### Two limits the host states rather than hides

A download published into a client's destination under the user's own overwrite action cannot be
rolled back: the temporary name is checked against the verified object immediately before the
rename, and a rename replaces atomically with nothing left to restore. What the destination held
before is gone, and this service keeps no copy of it, so a caller that wants one keeps it itself.
The no-replace publish has no such window, because a link that finds the name taken fails. The
window that remains is inside the service's own owner-only private directory, where anything able
to swap the temporary name could already have tampered with the bytes before they were verified.

A byte copy of a source this service does not own is not an atomic snapshot. Two reads that nothing
holds still are two reads, whether of one file being rewritten under them or of several files that
change between them. What the copy does is refuse every change the host can observe: the source's
identity, its size, its modification time, and the digest of a second bounded read compared with the
copy. A writer that reproduces the same interleaving in both reads is not excluded. Where the
filesystem offers a clone, `cloned_snapshot` has the property outright, and a caller that needs it
on a filesystem without one coordinates with the writer or copies the file itself.

### What this does not promise

Three residuals follow, stated rather than implied.

Handle-based resolution removes path-resolution races. It does not make an authorised file private
from another process running as the same operating-system user: such a process can open and write a
file this host has authorised, before or after it is published, and nothing in this crate prevents
it. What the host does instead is detect: `upload.finish` reads the whole staged file back and
refuses to publish bytes that do not match the declaration, a published payload's recorded identity
is compared before it is served, and every chunk's digest is compared against the bytes that come
off the disk. A tampered attachment is refused rather than delivered. For a source this service
never verified, detection is not enough and it stages its own copy.

Handle-based resolution removes the race between checking an *object* and using it, because there
is no path to re-resolve: what a handle is asked about is the object it was opened on. It removes
neither of two other things. One is what happens *inside* one resolution of a multi-component name:
something that moves a component while a read is resolving it can make that read reach an object
the caller did not name. The other is what stands at a name between one operation and the next:
publishing still names an entry in a directory this host holds open, and something can put another
object at that name between the check and the rename or the removal. What answers that is not the
handle but the identity recorded at the first open, compared again before the object is used, and
the read-back after a write, which is why every operation here that cannot be undone has one.

Containment is `cap-std`'s to enforce, by `RESOLVE_BENEATH` where the platform has it and by its own
component-wise resolution otherwise, and its documentation is the authority on what each of those
leaves open. What this crate adds on top is the identity check, which refuses a handle that is not
the object recorded earlier, and the single-component rule on everything that changes what a
directory holds. A multi-component read is not atomic with respect to the tree it walks, and no
read here claims to be.

Every operation that *changes* what a directory holds takes a single component, so nothing above it
is resolved at all: a create, a write, a removal, a rename and a link each name one entry in the
directory whose handle is held. That is deliberate, and it is the reason the case above is about
reads. A creation is the operation a later refusal cannot undo, so it never depends on a prefix
that could have moved between being checked and being resolved.

Where `openat2` with `RESOLVE_BENEATH` is available, Linux resolves an accumulated path in one
syscall and there is no window inside it. `cap-std` falls back to its own component-wise resolution
where that syscall is unavailable or returns `EAGAIN`, which is the same shape as the other Unix
platforms. `cap-std`'s own documentation is the authority on what that leaves open.

### What a file's own protection is, and how it travels

`AuthorisedFile` answers three questions about protection through the descriptor it holds, never
through a name: what access-control list the file carries, what user and group it belongs to, and
what its mode bits are. It can put all three back on another file the same way. That is what lets a
change set replace a destination without changing who may read it: the destination's protection is
read through the handle the apply already holds, put on the staged copy before the rename, and read
back off the published file afterwards. A read-back that does not match leaves the path unresolved
rather than reporting a change that altered protection.

Each platform keeps a list somewhere else and each is asked in its own way. On Apple platforms the
list lives beside the mode bits and is reached only through the platform's own descriptor
interface, which this crate calls in one module and nowhere else; the list travels as the
platform's own binary representation, so an entry's rights, its flags and the user or group it
names all survive the journey. On Linux the list is the `system.posix_acl_access` attribute of the
open descriptor, and a file whose protection is its mode bits alone carries no such attribute. A
list beside those three is a list this host can read, put back and compare.

On a Unix platform whose lists this host can neither read nor write, a destination is left exactly
as it was rather than replaced: a replacement that dropped a list would take protection away
without saying so, and refusing is the answer that loses nothing. The same applies wherever a
reading fails for any reason but absence, because a host that cannot establish what protection a
file has does not get to report that it has none.

## Verified downloads

One distinction decides everything else. A published attachment is written once by this service,
verified, and never written by it again, so it is read where it lies. Any other source is a file
something else owns, and an open handle does not make it otherwise, so the host stages its own
bounded copy and serves that. `download.begin` says which of the three cases it took, so nothing
has to infer it: `immutable_source` for an attachment read in place, `cloned_snapshot` for a
copy-on-write clone, `staged_snapshot` for a byte copy.

The first of those is worth stating exactly, because it is easy to read as more than it is. This
service writes an attachment once and no client can reach it: the staging area is the
environment's own, owner-only, and the bytes are named only by an opaque handle. What it is *not*
is protection from another process running as the same operating-system user. Such a process can
open and write the file, and nothing in this crate prevents it.

What the service does instead is refuse to serve bytes it cannot vouch for. The publication records
the payload's filesystem identity, every chunk's digest is recorded when it is verified, and both
are checked when bytes are served. The digest is the one that decides, because a replacement does
not always fail the identity check: a payload rewritten where it lies keeps its identity, and a
filesystem that hands a new file the identifier a removal has just freed gives a replacement the
same one. Changed bytes fail their chunk digest either way, so a download of a tampered attachment
is refused rather than delivered.

Staging a second copy of an attachment would not add a guarantee here. The same process could write
the copy, which the same digests would catch, and every download would charge the environment twice
for bytes it already holds. So the answer for an attachment is detection plus accounting rather than
duplication; the answer for a source this service does not own is a snapshot, because there the
bytes are not ones it ever verified.

A snapshot is taken one of two ways, and the result says which.

Where the platform and the filesystem offer a copy-on-write clone, the host clones the source:
`clonefile` on Apple platforms, the `FICLONE` ioctl on Linux. A clone is atomic with respect to the
source, so the snapshot is one revision of it whatever a writer does next, and the result is
`cloned_snapshot`.

Everywhere else the host copies the bytes, which is not atomic, and the result is `staged_snapshot`.
There the source's stable identity, its size and its modification time are recorded before the copy
and compared after it. If any of them moved, or the source grew past the size the snapshot reserved
for it, the snapshot fails with `SOURCE_CHANGED` and keeps a failed record. Metadata equality is
evidence, not proof: a writer that rewrote the same number of bytes and restored the modification
time would pass it. What the comparison rules out is every change that leaves a trace, and what the
chunk digests then rule out is a snapshot changed after it was taken.

That is why the metadata comparison is not the end of it. The copy's digest is compared with a
second, bounded read of the source, and a difference is `SOURCE_CHANGED`. Equal digests exclude
every change that left the source different from the copy at the verification read, which is what
makes an ordinary concurrent rewrite fail rather than serve.

What two uncoordinated reads cannot exclude is a writer that reproduces the same interleaving in
both of them: the first half of one revision and the second half of another, twice. A copy is not an
atomic snapshot and this document does not claim it is. Where the platform offers a clone, the
`cloned_snapshot` path has the property outright; where it does not, a caller that needs it has to
coordinate with the writer or copy the file itself. The one thing the host never does is serve bytes
it has not checked.

Either way the staged file is read back through its own handle and its digests computed from what is
actually on disk, so a snapshot never serves bytes nothing checked, and the chunks it serves come
from one revision of the file or the transfer is refused.

Resuming names the transfer. The same snapshot answers with the same identity, size, digest, chunk
layout and expiry. A snapshot that has expired, failed or been released is refused rather than
silently replaced, and a new transfer is required.

Read authority is rechecked on every chunk, not once at the start. A revoked read scope stops
further bytes at once; so does an attachment whose retention has ended. Every chunk's bytes are
rehashed and compared against the digest recorded for them, so a snapshot file tampered with after
staging fails integrity.

### The client's half

The host never writes to a client destination. `DownloadWriter` is the contract the client performs,
and it is in this crate so both halves run the same code.

It verifies every chunk against its own digest before writing it, refuses a conflicting duplicate
rather than replacing what was accepted, writes through a temporary file in the destination itself,
and checks the total size and the whole-file digest before the destination is named. An existing
destination is refused unless the placement carries the user's explicit overwrite action for that
exact destination, which is checked again at the publish because a destination can appear while a
download runs. A writer that is dropped without publishing takes its temporary file with it.

## A phone's uploads to a paired host

The companion application sends a phone's files with `kr-client`'s `uploads::send` on
`ChunkRoute::network`. Three things are the application's own and are kept in the application's
data folder, outside any state root.

**The owner of an upload.** An upload outlives the command that starts it. The application's desk
holds the plan, the progress the driver publishes and the handle that stops it; a command waits on
the outcome and may be dropped. A connection that ends pauses the upload and the next connection to
the host resumes it with the same transfer identifier. `uploads_open` reads every open upload (its
key, state, session, name, size, the chunks acknowledged and the chunks the file has, the driver's
stage, the handle once published, and the words that say what is wrong); `upload_cancel` reads
`upload.status` first, never cancels a published upload and answers from the host's answer.
A device holds at most two open uploads on a host, which is the host's own bound.

On a host whose grant answers to an organisation, an upload, its copy and a draft belong to the
account signed in when they were made: the entry carries the account's mark, a digest that says
nothing of who the account is. Apart from the freeing described below, the desk reads, shows,
resumes, cancels and removes only the entries of the account signed in at the moment of each call,
and an upload never resumes on a connection of another account. Another account's entries stay on
the device, hidden, and come back when that account signs in again. The host counts a device's open
uploads and drafts across all of the device's accounts, so another account's paused upload can hold
one of the device's two places. When the host refuses a begin for that count
(`RESOURCE_UNAVAILABLE`), the desk cancels the places that the paused or kept uploads of other
accounts hold, once, and tries the begin once more; a refusal for the file's size or the staged bytes
(`QUOTA_EXCEEDED`) frees nothing. If the host refuses a new draft at the device’s limit, the
desk checks other accounts’ drafts to free a slot. Note that only drafts with no attachments and
a known revision can be discarded this way. The desk retries creation once if a slot is freed.
If the desk cannot learn whether the host cancelled an upload of another account that it stopped
to free a place, that upload is shown as cancel asked until the host is reached under the
account that owns the upload, or a later freeing finishes the cancel.

Every command of the page that reads or changes an upload or a draft carries the mark of the account
the page made it under. On a host that answers to an organisation, a command whose mark is missing
or is not the signed-in account's is refused at its entry with the sign-in sentence, even when no
connection is held.

On such a host, the status of an upload is read only for a transfer that a record of the signed-in
account still holds. On such a host, a file is added to a draft only from a transfer that a record of
the signed-in account still holds.

A cancel asked while no connection to the host is open is kept in the entry and finished once the
host can be reached, unless the host already has the whole file, which the row then says; until then
the row says that the cancel was asked. An upload that has no transfer id, because the host did not
answer its begin or the begin was not yet sent, is forgotten as soon as its cancel is recorded. If
the application cannot write that record, the row says what went wrong and the cancel is kept in
memory only; a restart before the host is reached loses it, and the upload then follows the usual
rules of a restart.

**The store of open transfers, version 1.** `open-transfers/<key>.upload` is one JSON entry for each
upload, with exactly the members it names; `<key>.bytes` is the copy of a file the page handed over.
The entry is written before the call that needs it: before the reservation is asked for, when the
transfer identifier is known, and before the finish is sent, so a handle published behind a lost
answer is still found. A file with another version, a member more or fewer, or a name that is not
its key is counted and left. A restart reads `upload.status` of each entry before it acts. A
published upload keeps its handle and is never cancelled; one the host still receives resumes when
the copy is kept and its digest is the declared one, and otherwise the person is told it cannot
resume and offers to cancel it; one the host does not know is dropped with its copy. A
reservation whose answer never came cannot be found again, because the client holds no transfer
identifier for it: if the host agreed, it keeps the place until its 24-hour sweep, and the person is
told so.
A copy is removed when its upload is published, cancelled or dropped. An older release ignores the
folder.

**The draft the device keeps.** For each host computer, principal, and session, when a binding is first made, the mobile
computing device creates an unsent draft record (`<hash>.draft`) for the unsent draft. The unsent
draft record stores an unsent draft identifier, a content revision, and an ordered list of file
transfer identifiers.

The phone can retry the first bind once after a revision mismatch. The phone must first fetch the
draft metadata (`draft.read`) from the host. The phone must verify the absence of any bound files
in the host’s reply and verify that the revision matches the one received in the failed bind
response. If the phone already has a file bound to the draft, it cannot retry the bind this way.

If the edit (`draft_set_text`
through `draft.update`) is to **Send** or **Queue**, it must include the content revision the
user was viewing, and it will fail if there is a conflict. When the client loses the reply
to an edit request, it treats the revision as unknown. When the client still has permission
to save the entry but the local write fails, only that running instance of the app remembers
the uncertainty. On the next read of the same entry, the client attempts to save the unknown
revision locally again. Until that write succeeds, another instance of the app or the same
app after a restart may read the old revision. (The host will reject the revision if it is
out of date.)

A revision conflict can leave the file list unchanged. While the revision is unknown, **Send**
and **Queue** cannot use the draft. With **Check draft files** the host is requested to supply
the attachment list for the owner to check, even if the files are already displayed. The reply
contains no text and cannot confirm an edit.

Before a draft is queued or transmitted by a paired client, the saved draft entry is
annotated with one action ID, the method, its version and a digest that links the request to
the pairing, the draft revision and the ordered list of attachments. The draft message is not
annotated with the prompt, and the annotation doesn't constitute evidence that the message
was transmitted to the agent. All annotated draft entries use file version 2. Client
implementations that only support file version 1 refuse those entries and leave them
untouched. All non-annotated draft entries use file version 1.

The device may keep a local identifier for the press that submitted the draft. It stays on
the device. If the page closed before receiving the action ID, only the matching active
submission can supply the local identifier.

A second hash value is also stored in the annotation. This enables the client to validate a
delayed receipt for the original prompt even after an edit or a change to the attached
files, but such a receipt cannot be used to remove the changed draft entry.

Before the unsent draft is submitted, it is compared to the stored unsent draft including the
unsent draft identifier, the content revision returned by the edit, and the same file transfer
identifiers in the same order, and while the submit is in progress, other updates to that unsent
draft record within the same application instance are blocked. The device may replace the
exact submitted draft with a delivery proof in the same local file after a confirmed applied
response or receipt. If the outcome is unknown, the phone leaves the draft entry in
place.

A direct response is only definitive if it is sent in response to a typed request to the
upstream service, or via an authenticated hook, and it matches the agent binding revision.
Terminal input is not sufficient to verify that the request succeeded. To verify an applied
receipt, the phone checks the action ID, the device's principal, the method, the method
version and the hash of the request. If the phone is unable to verify the response, it can't
know if the request succeeded. The phone keeps the original action ID.

The paired client may request the receipt when the session is reestablished if it still has
access, but the prompt itself is never retransmitted automatically. The separate note on the
phone cannot be identified from the annotation alone. The device may retire only the
matching draft in the same local file after a confirmed applied receipt, when the connection
to the worker is live. If writing that file fails, the outcome on the host does not change.

The device checks the current session opening, worker connection, account and pairing before
retiring the draft. It replaces the draft entry atomically. The version 2 delivery proof
identifies the device, account, target, draft and action. It contains the delivery digest,
but not the message content or files. As far as the composer page is concerned, there is no
current draft for that action. The local proof can be replaced with a new draft and is
discarded when the host is forgotten. If the phone still has the marked
entry, it can check the receipt again when the session is reopened. A failed lookup or a
pending receipt cannot confirm success. The device can verify a new applied receipt for the
same action against the saved proof after an app restart. The fact that there is no current
draft is not enough on its own to show the action was delivered. The action ID and a
corresponding entry in the local file are necessary for verifying the applied receipt for
the file prompt. Reading the action status alone cannot clear the note. Open
the session through the pairing with permission to view the session, upload files and send
prompts. On failure or unknown result, check the session because the previous prompt may
have been or may still be run.

When the WebView has an unresolved Send or Queue request, it may remember the note ID, draft
ID, draft revision and the ordered list of transfer IDs to help it recognise the note that
was originally submitted. This information cannot be used to modify the native draft.

Once the device has verified the applied result and confirmed that it
retired the matching draft,
it may clear the corresponding note. If the draft has files that were added after it was
submitted, it must be a higher revision of the same draft and the extended ordered list of
transfer IDs must still start with the original ordered list of transfer IDs. The newer
draft must not have an active submission ID or a pending or unconfirmed Clear request. The
client must validate the note ID, session and conversation, note text and original order of
the transfer IDs before clearing the text of the original note. The same text in a different
note is not sufficient. If any of these
cannot be verified, including for earlier records, the phone must keep the note for review.
The files and any more recent text stay in place even after a confirmed later bind.

If both programs use the same file lock, then both verify that the entire saved entry still
matches while holding that lock before they overwrite it or delete it. A late response will
not delete
a newer edit or a different submission at the same revision, even if the server reports that
the draft is missing.

A version that predates the file lock may overwrite or delete a newer draft entry.

Removing a bound file ends the whole unsent draft (`draft_end` through `draft.discard`).

A prompt receipt cannot change the saved entry while a Clear request is pending. If a Clear
request is pending or was refused, the phone must keep any submission annotation.

The phone checks the draft ID, the transfer identifiers in binding order and the revision when
known. If the host reports a conflict on a discard request (`draft.discard`), the phone may
request the current list of files on the draft. The phone must verify the user account and active
session before displaying the list for a new decision to clear the draft files. The list does not
replace the saved attachments or authorise a prompt.

If the host declines a new discard because it has already recorded the prompt, the phone
keeps the draft as it is and shows the host's list for another Clear. No answer from the
host removes the draft from the phone.

**Remove from phone** is a separate press that the person can make on a draft that a prompt
named, whatever the host said of that prompt except that it performed it, on a draft whose send
is unconfirmed, on a draft held after a send, on a draft whose Clear is pending or unconfirmed,
and on a draft whose Clear the host refused. A restart forgets a prompt that the host refused,
so after one the offer for that draft returns only when the host refuses a Clear. The press
asks the host nothing and needs no review and no confirmed revision, but it can stop until the
host answers the earlier prompt (below). The phone
compares the draft the person saw (the draft ID, the revision, which may be unknown, and the
transfer IDs in binding order) with the saved entry for the same account and session. It
removes that entry only if they still match, and keeps a draft that changed since. The press
also names the action ID of the entry's marker that the phone saw, or none, and the entry stays
when its marker is another one. The press sends no discard request, no draft read and no prompt.
The phone reads the draft while it is in contact with the host, so out of contact the press
changes nothing and says to reconnect. The device does not remove the note. The marker holds the
action ID of the prompt that used the draft, and the removal deletes it. Before the phone removes
the entry, something else must hold that ID: a row of the phone that waits on the host and names
it, or the row that the marker's press made, saved on the device. That row takes the ID only under
the checks that link a row to a receipt: one row has the press ID, it has no action and no
share, its recorded draft, revision, ordered files and destination are the marker's and the
live conversation's, and, once the phone has read the action, the method (Send or Queue) is the
one that press sent. The host's word that the action is settled also suffices. If no row can hold
the ID and the host has not settled it, or the device could not save the rows, the press stops,
removes nothing and says that the draft stays. The phone reads the draft again after a prompt
that the host holds without performing, so the first press names the marker. The host's answer
that it holds no record of the action does not count as settled, because a request still in flight
could arrive later: the press stops then too. The stop has no end of its own. It ends when a row
of the phone names the action, or when the host says that it performed, refused or rejected the
prompt; while the host leaves the prompt unknown, or the phone cannot read its record, the draft
stays on the phone. A bind or text edit after the prompt strips the marker of its proof, also
when the edit succeeds; an edit that the host refuses outright puts the proof back. A row that
names the action keeps the ID through such an edit. The edit of **I checked; send anyway** can also
happen when no row names the action. An edit that is lost with no row naming the action leaves a
marker whose ID no read of the draft shows, so a press names none and the removal deletes that ID.
The press sends the host
nothing and changes none of its records. When the press gives a row the action, the phone's check
of that prompt by its action ID starts again and reads at once: that read asks for the prompt's
record, not for the draft, and the press does not wait for it. The phone says that the host
keeps its draft and files, and that a waiting prompt can still run. While a Clear is pending or
unconfirmed it does not say that the host keeps its draft and files: it says that the press sent
nothing and that the earlier Clear may have worked, and, while a prompt waits, that the prompt can
still run.

If a send is refused while the phone has no confirmed revision of the draft (a bind or a text
edit was stopped or its answer was lost), the refusal ends only the link between the prompt
and the draft. The phone reads nothing from the host to settle it. The text, the files and
the draft's state stay as they were, and **Remove from phone** stays offered. A failed or lost
read of a receipt is not a refusal.

If there is no response to `draft.discard`, the phone retains the exact request with the
original action window. Reopening the session does not repeat the request. When the owner
selects **Check draft files**, the host is asked for the original response on another
connection to the same host as the same principal. If the discard is confirmed, the matching
entry is removed. A discard conflict allows an ordinary owner read.

Clear cannot be checked on the original connection. If the original connection is still
open, reconnect to the same computer before checking it. A missing draft does not prove that
the Clear request succeeded.

If the original lookup returns `OUTCOME_UNKNOWN`, the phone can request a conditional
`draft.read` only if the full action window plus an additional 30 seconds had elapsed when the
lookup began. The interval is measured from the first send or lookup since the app was started.
Waiting alone cannot settle the discard.

The phone revalidates the target, the session opening and the account. The transfer IDs, file
names and sizes are validated against the phone’s upload records for that account or the stored
attachments. All stored attachments must be present. The stored pending request is retained if
the draft is not present or the phone cannot validate the response.

After a successful conditional check, the stored attachment bindings are kept. The stored
pending request is replaced with the original action digest and ID in `lastUnknownDiscard`. The
result is indeterminate and the stored draft is only usable if the previous revision was
already known and both the sequence of transfer IDs and the revision match. Otherwise the
revision remains unknown and the validated file list is displayed for the owner to check. The
button for Clear needs to be pressed again. The validated sequence of transfer IDs and revision
are used for the new request to discard the draft.

If a conditional check succeeds but the client cannot verify both the previous revision and
the original list of transfer IDs in order, the client retains whatever information it has
to validate a receipt for the original request but that receipt can no longer be used to
remove the saved draft entry.

A draft entry this device cannot read, because another release wrote it or because it is damaged, is
a failed read and not an absent draft: `draft_create` refuses it, and the page keeps that session's
files hidden and holds a prompt that names the draft until the draft can be read. The same holds
when the application's list of uploads cannot be read: the page offers no restored file until a later
read succeeds.

When the signed-in account changes, a sign-out included, a window whose last connection was to a
host that answers to an organisation takes that host's files off its composers, keeps the text of
each draft, discards nothing the application keeps for the host or the device, and, when it removed
any, says so once. Drafts of the host on this computer are left alone, except that a card still
going up is taken whatever its host. The files of the account now signed in are read back from the
application and shown again.

The phone's picker hands the application at most 64 MiB (`MAX_HANDED_BYTES`), whatever the host's
2 GiB bound on one upload.

## Offering a file to a phone

In the current release, `kr-open-link` sends only links. The worker refuses file items, and the
controller refuses both methods below. The following table describes the protocol to be used in a
future release.

| Method | Effect | What it does |
| --- | --- | --- |
| `offer.begin` | read | Stages the copy of one offered file and describes its chunks. Only the owner's paired phone may ask, only while the offer is open and privacy mode is off |
| `offer.acknowledge` | write | Says the phone has the whole file: the caller's own copy is released and the offer ends as answered. A repeat answers as the first did |

`offer.begin` names the environment, the session and the offer. `offer.acknowledge` names the
environment, the session and the transfer that `offer.begin` answered with. Neither accepts a path, a
folder or a scope: a request that carries one is refused when its parameters are read.

The chunks travel on the download stream kind. The host lists that kind in `transfer.streams` only to
a connection that selected the file capability, so a phone that did not select it reads the list it
always did.

The service copies no more than the number of bytes it reserved for the file. The copy expires
after 15 minutes of inactivity and remains valid for at most two hours. However, each time a chunk
of the file is successfully read, or a download is resumed from an earlier point, the service
resets the idle timer to 15 minutes, but only if the host can verify that the copy belongs to the
current boot. Otherwise, the service uses the existing wall clock deadline. If the copy was
created without a boot ID, it expires after 15 minutes, regardless of whether the download
continues.

On Unix, a host path under `/dev` (and, on Linux, under `/proc`) is refused as a device before
anything is opened. Those folders hold devices, descriptors of the opening process and files of the
kernel, so a regular file there is refused too.

The JSON schema validates that the number of characters in the paths and the file name does not
exceed the limit. However, the decoder counts the number of bytes in the UTF-8 encoded string.
Therefore, a file name with multibyte characters can pass the schema check and still exceed the
byte limit.

## Attachments, drafts and insertion

`upload.finish` returns an `AttachmentHandle`: an opaque, environment-bound identity with the
verified size and digest of the bytes behind it, the media type the client declared, the original
filename as metadata, a bounded preview where one could be made, and an expiry. It carries no host
path.

`presented_as_image` is true only when the bytes decoded as one of the four supported formats. An
adapter reads that rather than guessing from a declared media type or a filename, which is how
unsupported media transfers as a file without being offered as a model image.

A draft (`draft.create`) is durable and device-owned, with its own revision. Every update
(`draft.update`) and every binding names the
revision it expects, and a mismatch is `DRAFT_CONFLICT` that changes nothing. Losing a connection
removes an attachment's association, not the draft.

The client and daemon must negotiate `draft.clear` on the connection used for `draft.read` or a
new `draft.discard` action.

The draft may be read using `draft.read` by the owner only. The `draft.read` reply returns the
draft identifier, target, state, and revision. It returns the transfer identifier, original file
name, and file size in bytes for all attachments, ordered by binding. It does not return the
draft body, file data, file previews, host paths, or the read grants.

An ordinary `draft.read` provides no information about an earlier discard. The original action
is referenced by `after_discard` for recovery on a paired connection. The host must confirm
that the discard can no longer commit.
If the draft message is not found in the initial lookup, `INVALID_ARGUMENT` is returned even
if a receipt exists. If the draft message is found in the initial lookup, and the transfer
journal contains the original action for that principal, `OUTCOME_UNKNOWN` is returned
without a message attachments list. The caller can then look up the original result.

To discard an unused draft, submit the transfer identifiers of all of the file attachments
exactly once, in binding order in the `expected_transfer_ids` field. If there are no file
attachments, submit an empty list. A supplied revision (`expected_revision`) must also match.
One transaction deletes the draft,
its attachment records and its prompt record, and revokes the read grants of its attachments. Only
the draft's own principal may end it: another principal's draft and a draft that is gone are refused
alike, `INVALID_ARGUMENT`. A draft that a prompt named, or that holds an attachment `inserting`,
`accepted_by_agent` or `unknown`, is refused `DRAFT_CONFLICT` and nothing is deleted, because those
records show what the agent was offered or took: such a draft is kept. Attachments
`recorded` or `failed` go with the draft: the agent was given nothing from them. Ending a draft
commits no outbox row; the action's own record and its retained answer are its trace. The call
changes no upload: the bytes, their quota charge,
the session an upload was bound to and its expiry stay as they are, and only `upload.cancel` of an
upload still receiving releases bytes. An authorised caller can look up the original stored
response by resending the same request to discard the draft. A draft not being present does not
indicate the previous discard request result.

The `draft.create`, `draft.update`, and `agent.draft.add_attachment` actions return the draft
text, bound attachments, and any previews. That reply has to fit the frame that carries it, so
its encoded size is checked *before* the mutation commits and the refusal is `QUOTA_EXCEEDED`
with what to remove. Checking afterwards would leave a caller with a committed effect and no
receipt, which is the one outcome an action identifier exists to avoid.

`agent.draft.add_attachment` binds a completed handle to a draft and records that the adapter was
asked. A binding has five possible states. `recorded` means that the adapter was asked, exactly that
and no more. `inserting` means that a session's worker claimed this binding to offer it to the
agent, and hasn't yet reported back. `accepted_by_agent` means that a session's worker has reported
the upstream's acknowledgement of that offer, and includes evidence for this. This state is only
achievable in this way. `failed` means the offer was refused or never made, and the reason is
recorded when there is one. `unknown` means the offer may have reached the agent and no answer came
back. The `failed` and `unknown` states are designed to allow re-attempts: in these cases, both the
draft and the published attachment are left in place, and attempting to bind the attachment to the
draft again is treated as a new attempt.

When a session is recorded as closed, each binding which is in the `recorded` or `inserting` state,
and whose draft targets the session or was sent to it, or whose upload belongs to the session, will
be transitioned to the `failed` state, without reason text. In addition, all drafts targeting the
session will be marked as `orphaned`. Orphaned drafts are not purged, but nothing will be offered
from them. A draft that was only sent to the session, or that holds an upload of it, has its
bindings failed and is not orphaned. A draft takes one revision for the whole closure. Bindings in
the `accepted_by_agent` or `unknown` state will not be modified, because the first is evidence and
the second is not known. From then on `SESSION_CLOSED` refuses a new draft for that session, a
binding, the record of a new prompt or a worker's report for a draft of that session, and a binding
of an upload that belongs to it. Receipts will however still be generated for exact re-prompts that
the worker can answer. The write is queued after the registry records the closure, and the refusal
starts when that write commits. If the daemon is stopped before it has had a chance to act on the
session being closed, it will do so when next started, before serving any transfer. It will also be
attempted as part of the hourly sweep if it has not succeeded.

The attachment and the draft must belong to the same principal, and to the same session where both
name one. An attachment bound to one session would otherwise be retained against that session while
a draft for another held it.

A contribution declares what one operation accepts before anything is offered: the media types, the
selected model's size limit, how many attachments a draft may carry, the insertion method and any
external destination. The host checks the handle against that declaration. An operation that claims
a model media capability cannot bind bytes that did not decode as an image.

A declared external destination is a disclosure, and the host's job is to keep it. It is recorded
with the binding and returned by the draft, so a client can show where the bytes go before the
prompt is submitted and can still say so afterwards. A destination declared without being named, or
longer than a person reads, is refused: an unnamed destination discloses nothing. The host does not
resolve the destination, reach it, or check it against anything; it refuses to lose it.

Section 12 allows three insertion methods and no others:

| Method | Needs a readable path | What it is |
| --- | --- | --- |
| `typed_submission` | no | A typed submission against the exact upstream binding |
| `verified_composer_insertion` | yes | Insertion into a native composer behind a qualified atomic editor boundary |
| `manual_terminal_workflow` | yes | The user performs the native operation after an environment-local transfer; the host gives the staged file's path under a read grant, with no shell quoting |

The two that need a readable path get an `AttachmentReadGrant`: one file, read only, one purpose,
fifteen minutes. The staged file is inside the environment's state directory and outside every
repository, which is what keeps an upload from becoming a file in a working tree. No sandbox is
widened and no file is placed in a repository. A typed submission needs no path when it is bound
and is given none; the claim of an offer to an agent issues a grant over the one file, as
described below.

A local caller that holds the necessary rights can have the daemon bind a `manual_terminal_workflow` once the transfer has completed and the attachment is published, subject to the checks above. The binding needs no declaration from an integration, because nothing is put in front of an agent. The reply carries the host path of a read grant, which holds for fifteen minutes, and the person performs the native operation with that path. The path is not quoted for any shell.

A `typed_submission` reaches the agent through an installed integration, so the daemon binds one only for a contribution that an admitted package declares. A package declares it when it uploads to its upstream (`upstream_upload`), its connector table says for `prompt_submit` where the files of a prompt go, and the contribution is what the package declares: the operation is `prompt_submit`; the media types are the same set of lower-case names; the largest file and the count are equal; the external destination is equal as the exact text a person is shown; and a contribution that names an image type states a model media capability. The daemon computes the admissions in force for each such binding that reaches the transfer service (an exact repeat of a completed action is answered at the door from its record, before any of this), and reads the packages they name only after it has looked for the retained record of the action, so a binding that has its record is answered from it and no package is read. A package that the reading leaves out because another admitted package integrates the same command is known not to declare: it counts as a package that does not declare, and not as one that could not be read. A contribution that no package declares is rejected with an error of type `UNSUPPORTED_CAPABILITY` that names the path, before the transfer service checks the draft, the attachment or the contribution, and the refusal is kept as the outcome of the action. When the admissions cannot be computed, or no package declares the path and an admitted package could not be read, whether the path is declared is not known: the daemon answers `RESOURCE_UNAVAILABLE` and keeps nothing, so the same action asked again is decided again. No package declares a `verified_composer_insertion`, so it is always rejected with `UNSUPPORTED_CAPABILITY`. Nothing is bound by a refusal and the revision of the draft does not change. The declaration meant here is an integration's, whereas the contribution described above is the caller's statement of what one operation accepts.

### Offering an attachment to an agent

A session's worker offers an attachment to its agent in three steps, and the daemon answers one
more question, the submission, for a draft that a prompt has sent to the worker's session. At each
step the worker asks the daemon a question on the daemon's rendezvous endpoint. The daemon answers
the question only for the process recorded as the worker for the session. The worker includes the
name of the actor for which the action is to be performed. The transfer service looks for the draft
among that actor's drafts.

The worker first asks what a draft holds. The daemon answers with the revision, state, session,
application instance and a list of each binding's attempt, state, media type, size, digest and
destination. The daemon does not include the draft's text or the attachment's file name. If the
draft is not among the drafts of the actor or if the draft's session is not the same as the worker's
session, the daemon answers that the draft is unknown. If the draft targets no session or if the
draft has been sent to a session by a prompt, the daemon reports a conflict.

The submission is asked in place of the facts. The daemon answers it for the same process and
the same actor, and only for a draft that a prompt has sent to the worker's own session: a draft
that no prompt has sent, and a draft that targets no session, are a conflict, and a draft of
another session or actor is unknown. The answer holds the draft's text and the same facts as the
offer's, read in one step of the store, so the text, the revision and the list of bindings belong
to one revision of the draft. The text is sent as stored, within the bound that holds for every
reply that carries a draft.

The second question is the claim. The worker names the binding, the attempt it read, the most
attachments the operation accepts, and the deadline of its action on the boot clock. In one
transaction the transfer service checks that the draft is open, targets this session and has not
been sent by a prompt. It checks that the binding is `recorded` at that attempt and is a typed
submission, and that the attachment is published, so there is a file to offer. It checks that the
draft holds no more attachments than the operation accepts, and that the deadline has not passed.
The deadline is read once the transfer service holds the store, so a claim that waited past its
deadline is refused. It also checks that the draft would still fit its reply with the longest report
that each offer in flight can still receive. If all of that holds, the transfer service sets the
binding's state to `inserting` for its owner, which is the actor and the action together, issues a
read grant over the one file, and increments the draft's revision. The same claim by the same owner
at the same attempt returns the same grant and the draft as it now stands, so a reply that was lost
leaves nothing behind. No claim is made while the journal still holds sessions of an earlier build.

A claim whose `at_submission` is `true` is the claim for a draft that a prompt has sent to this
session. It requires that a prompt has sent the draft to this session, where the claim of an offer
requires that none has, and every other check above holds. A claim whose `at_submission` is false,
or that carries no such member, is the claim of an offer, and its bytes on the wire are those of a
claim of a worker of the retained level.

Last, the worker reports that the attachment was `accepted_by_agent`, providing provenance and
evidence, or that it `failed`, providing a reason, or that the attachment was `unknown`, providing a
reason. The transfer service accepts the report only from the owner of the claim, only at the
claim's attempt, and only if the binding's state is `inserting`. Bytes written into the terminal are
not evidence, so it refuses a report of acceptance with that provenance. It truncates the evidence
or reason to 512 bytes at a character boundary, and it revokes the claim's grant. A report repeated
unchanged, with the same state and the same text, returns the state that was recorded; the
provenance is not stored, and is not compared. The service refuses a report, whether from the owner
or another process, with a reason of `SESSION_CLOSED`, if the session has been closed.

As long as a binding is `inserting` no prompt may mention the draft, and the draft's attachment may
not be bound again. Once a binding is `accepted_by_agent` the attachment may not be bound again. To
ensure that a reply can always be sent, the longest possible reply is measured before each mutation
is committed. For each binding that is `inserting` the longest possible evidence is included in the
measurement. For each draft the longest possible state is included in the measurement. Thus, a claim
will never be made that would prevent a report from being made, and a draft that can be read can
still be read when its session closes.

The request that carries the offer to the upstream holds the grant's path, the file's size and its
digest, and not the file's name. It is up to the receiver to read the file and check it against the
size and the digest before answering the request (the host cannot tell whether the receiver has done
so). `accepted_by_agent` therefore means that the receiver of the typed request acknowledged it when
the file the grant refers to was available to it. It does not mean the agent has used the file, or
even knows what it is.

## Previews

Section 14 fixes four numbers and a format list: 40 megapixels of input, 256 MiB of decode memory, a
16 MiB decoded-thumbnail budget, and PNG, JPEG, WebP and the first frame of a GIF. The `image` crate
is pinned at 0.25.10, and the module runs only the decoders named below.

WebP is on that list and is withheld, as it’s possible to create a file of a few kilobytes that will
make the lossless decoder allocate hundreds of megabytes that no bound on pixels can catch, as the
number of Huffman groups it needs is read directly from a 16-bit field in the metadata and a set of
tables is allocated for each group. As such, the preview module doesn’t pass WebP images to the
decoder at all, but instead directly returns that there’s no preview available for the image and the
reason `no preview for this format`. The transfer itself succeeds, because an attachment without a
preview is still an attachment. The preview module runs only PNG, JPEG, and the first frame of GIF
images, and is able to detect WebP images from the file container’s 12-byte signature.

That refusal does not depend on what is linked, as the terminal engine depends on the `image` crate
with the default set of formats, and the crate will only be compiled once due to how cargo resolves
dependencies. This means the daemon and worker both have the WebP decoder available. Terminal output
cannot reach it: the terminal profile classes the three sequences that carry an image (an iTerm2
file, sixel and the Kitty graphics protocol) as extensions and withholds them, so none of them gets
to the grid that would decode it. WebP previews return when WebP decoding is bounded in what it
allocates.

Two of those numbers need this crate's own enforcement rather than the library's. `image` documents
its allocation limit as advisory, and its decoders hold more than the output while they work, so the
limit is set on the decoder *and* the decode is refused in advance on a charge this crate makes: the
declared pixels at sixteen bytes each. Sixteen is the worst case among the decoders the module
runs, a PNG decoded to sixteen-bit RGBA or a GIF frame held beside the image it crops into, with
room left for a compositing decoder holding its output, its frame and its canvas at once. The
charge belongs to the pins in the manifest and is re-derived when they move.

It bounds the *pixel* buffers, which is what image dimensions decide. It does not bound every
structure a codec can allocate from its own metadata, and where a pinned decoder does that the
answer here is not to run it: that is why WebP is withheld above. Among the decoders it runs, the
pixel charge is the bound, and a decoder whose metadata could allocate past it is one this host
does not run.

An image whose charge is above the budget publishes as a file. What that establishes is a bound on
the *pixel* buffers of an accepted image, not a proof that an accepted image cannot make a decoder
allocate more: the paragraph above says where it does not reach. In practice the budget is the
binding limit, at sixteen megapixels rather than forty.

The dimensions that are charged are the ones that get allocated, which is not always the ones a
header reports. A GIF's logical screen can be one pixel while its first frame is eight thousand by
six thousand, and the decoder crops the frame into the screen, so the frame's own extent is read
from the image descriptor and charged instead.

The encoded input is bounded too, at 48 MiB, because both reader passes are taken over the same
handle and a small image with a large trailing payload would otherwise spend the budget in the pass
that was supposed to read a header.

The third is a bound the specification does not state and a result cannot do without: a reply travels
in one frame, and a draft's reply carries one preview per bound attachment. So an encoded thumbnail
is at most 48 KiB, and an image whose thumbnail does not fit is re-encoded at 320, 192 and then 96
pixels until it does. A ninety-six-pixel thumbnail of ordinary content is a few kilobytes, so the
ladder ends there in practice; an image whose thumbnail still does not fit publishes with no preview,
which is the same answer as any other refusal and is what the `ThumbnailTooLarge` refusal is for.
The dimensions are also re-checked on the decoded image rather than trusted from the header, because
a GIF's logical screen is not always its first frame's size.

The format comes from the bytes. A declared media type is a claim and an extension is metadata, so
the crate's own sniffing decides which decoder runs. The dimensions are read from the header before
anything is decoded, which means an image above the pixel limit costs a header read rather than an
allocation. A GIF decoded as one image yields its first frame and reads no further; the animation
interface is a separate call this crate never makes.

HTML and SVG stay files. Rendering either needs a reviewed renderer, and this is not one, so both are
refused by declared media type and again by the bytes.

When a decode fails, or the image is too large, or the format is one this decoder does not
handle, the attachment publishes with no preview, the reply says why, and the original file is
untouched. Nothing invents a placeholder image to stand in for it.

## Errors

| Code | When |
| --- | --- |
| `ATTACHMENT_INTEGRITY` | a chunk, a size or a whole-file digest did not verify |
| `SOURCE_CHANGED` | a declaration changed, a source moved under a snapshot, or a snapshot is gone |
| `QUOTA_EXCEEDED` | a per-file or per-environment byte limit |
| `RESOURCE_UNAVAILABLE` | the device's concurrency ceiling, a transfer in a state that admits no more, or a binding by `typed_submission` for which the admissions could not be computed or an admitted package could not be read, so that whether an integration declared it is not known (nothing is kept, and the same action asked again is decided again); a package left out because another integrates the same command is not one that could not be read |
| `DRAFT_CONFLICT` | the draft is not as the call needs it: its revision is not the one the caller expected, an attachment of it is being offered to the agent or was accepted, a claim or a report does not match the binding it names, or a prompt names a draft written for another application or under another binding revision of the application it is for |
| `PERMISSION_DENIED` | a name that leaves an authorised directory, or a revoked scope or grant |
| `ENVIRONMENT_UNAVAILABLE` | the request names an environment this service does not own |
| `ID_CONFLICT` | one action identifier used for two different payloads |
| `INVALID_ARGUMENT` | a malformed request, or an identifier that names nothing this caller owns |
| `STORAGE_UNAVAILABLE` | the journal or the staging area could not be used, including a name the storage would not answer about |
| `UNSUPPORTED_CAPABILITY` | a binding by `typed_submission` whose contribution no installed integration declares, or by `verified_composer_insertion`, which none does |
| `SESSION_CLOSED` | a new draft for a session whose closure is recorded, a binding, the record of a new prompt or an adapter's report for a draft of such a session, or a binding of an upload that belongs to one |

An identifier that names nothing is `INVALID_ARGUMENT` rather than a code of its own, and an
identifier that names another principal's transfer or draft gets the same refusal with the same
message. A caller therefore never learns from the error whether something with that identifier
exists.

A name refused by the authority and a name the storage would not answer about are different
answers. A traversal segment, a link, the wrong kind of object, a changed identity and a name that
is absent are all `PERMISSION_DENIED`. A full disk or a read failure is `STORAGE_UNAVAILABLE`,
because the caller should wait rather than change its request.

## What a caller builds on

The Rust API is `kr_transfer`. A host opens `TransferService::with_clock(&environment_paths, clock)`
with a clock it can vouch for, calls `recover()` before serving anything, and drives the methods
above; the control daemon does exactly that in `crates/kr-controller/src/transfer.rs`, with its own
wall clock. A client that wants a file on disk uses
`DownloadWriter`, which never holds more than one chunk in memory. A caller that needs a readable
source registers it with `register_scope` and addresses files beneath it by relative name.

`AuthorisedDirectory` is the type the project and change-set services reuse. The policy is the
same whether it authorises a staging area, a repository working tree or a client's chosen
destination.

The daemon side is `crates/kr-controller/src/transfer.rs`: it binds the attachment-chunk endpoint
with `bind_chunk_endpoint`, serves it with `serve_chunks`, answers the service's one question about
session retention, and sweeps hourly. Everything else a transfer method needs, from the action
window to the receipt, is the daemon's ordinary path.
