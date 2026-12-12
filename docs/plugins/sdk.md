# Answering approvals from a declarative package

A package with no component can declare everything an answer to its application's approval needs.
Three declarations have to agree. The connector table says where an answer goes, the manifest
registers an action that answers through that place, and every call to the action names the pending
resource it answers. A document drawn for one request can also say that its controls are for that
request alone.

This guide is for a package that ships no component. A package that does, and is trusted to decode
a request, has the request read and its answer written by its component, and the table's answer is
not written for it (see the plugin runtime guide). A package trusted to decode and not to answer
gives a request its meaning and no rich answer. A bridge channel's answer is written by the host
from the validated decision, whoever read the request.

The destination, the action and the visibility declarations are in version 0.1.1 of the package
contract. A package that uses only those declares `"sdk_range": ">=0.1.1, <0.2.0"`. A host on 0.1.0
cannot read the new members and refuses such a package. The `decision_response`, `observation` and
`operations` members of a table are in version 0.1.6: a package whose table declares any of them
declares `"sdk_range": ">=0.1.6, <0.2.0"`, and a host on an earlier contract refuses it.

The `hook_events` member of a connector table is in version 0.1.8. It says where a bridge's
forwarder finds the event and the session in the application's hook input and which of six reports
each event name stands for; a table without it means Claude Code's names. A package whose table
states it declares `"sdk_range": ">=0.1.8, <0.2.0"`, and the package check refuses a table that
carries it under a range that admits an earlier SDK version or one with a prerelease part. The
plugin reference's [Hook events](README.md#hook-events) section holds the grammar.

The `placement` member of a connector table is in version 0.1.9. It says where the files of a package's
native bridge are placed under the account's home and the closed shape of each; a table without it
means the layout the host holds for the application's label. A package whose table states it declares
`"sdk_range": ">=0.1.9, <0.2.0"`, and the package check refuses a table that carries it under a range
that admits an earlier SDK version or one with a prerelease part. The plugin reference's
[Placement](README.md#placement) section holds the grammar and what the host checks.

The `launch_variables` member of a connector table is in version 0.1.10. It lists the environment
variables the package's command integration sets, each by exact name and value with a reason for
reviewers; a table without it declares none. A table that states it needs an `sdk_range` written in
release versions only that admits no SDK version before 0.1.10, such as `">=0.1.10, <0.2.0"`; the
package check refuses a table that carries it under a range that admits an earlier version or has
a prerelease part. The plugin reference's [Command integration](README.md#command-integration)
section holds the rules.

The `acp` member of a connector table is in version 0.1.11. It pins what the host's ACP client reads about
the package's agent: the protocol version the agent is qualified for, its dialect, the tool kinds a
person may allow once and the prompt prefixes that are refused. A table without it means what it meant
before: the host starts no agent of the package in ACP mode from it. A table that states it needs an
`sdk_range` written in release versions only that admits no SDK version before 0.1.11, such as
`">=0.1.11, <0.2.0"`; the package check refuses a table that carries it under a range that admits an
earlier version or has a prerelease part.

The `acp_launch` member of a package's `plugin.json` is in version 0.1.11. It states how the
package's agent starts in ACP mode: the command, the platforms, the variables the host copies from
the person's shell and the variables it sets, with the publisher's own words. A manifest without it
means what it meant before. A package that declares it states `"sdk_range": ">=0.1.11, <0.2.0"`,
and the package check refuses a manifest that carries it under a range that admits an earlier SDK
version or one with a prerelease part. A host on an earlier version tests `sdk_range` before it
fetches the package, so with that range it never reads the manifest. A host that is rolled back to a
version before the member, with such a package installed, reads the package's manifest as corrupt
and stops the whole package, not only its ACP mode. The plugin reference's
[ACP launch](README.md#acp-launch) section holds the rules.

Version 0.1.12 adds the `attachments` member to an operation route. It says where the files of a
prompt go in the request the host writes, for an application that takes files with its prompt. Only
the `prompt_submit` route can state it, and a route that leaves it out is written as before. A table
that states it needs an `sdk_range` that names release versions only and admits nothing below
0.1.12, such as `">=0.1.12, <0.2.0"`. So does a package whose manifest contributes attachments,
whether or not its table states the member. The package check refuses a range that admits an
earlier version or has a prerelease part. [What the host writes for its own
operations](#what-the-host-writes-for-its-own-operations) has the grammar.

Version 0.1.13 adds the `agent_message` member to a table's `observation`. It names the notification
that reports one completed item with its whole text, and the three places in it that hold the
thread, the application's identifier for the item and the text, so that the host can show what the
agent said as the agent's own words. A table that leaves it out gives no words, as before. A table
that states it needs an `sdk_range` that names release versions only and admits nothing below
0.1.13, such as `">=0.1.13, <0.2.0"`; the package check refuses a range that admits an earlier
version or has a prerelease part, and a host on an earlier SDK refuses such a package for its range
before it reads the table. [What the host reads from a stream](#what-the-host-reads-from-a-stream)
has the grammar.

Version 0.1.14 adds the `terminal_commands` member to a connector table. It lists the commands that
the package's agent takes at its own terminal, each as a `name` and a `summary`, for the build the
table is qualified for. A name is one token written without its marker, at most 64 characters, with
no `/` or `$`, no white space and no control character; a summary is the package format's summary
text. No two entries have one name, and the list holds from one to 64 entries. The list describes
commands and nothing more: it registers no operation, grants nothing, and no host writes a command
to a terminal from it. A host shows the list to a device that may view the session, and only where
the installed build of the agent is one the package is qualified for. A table that leaves the member
out declares no commands, as before. A table that states it needs an `sdk_range` that names release
versions only and admits nothing below 0.1.14, such as `">=0.1.14, <0.2.0"`; the package check
refuses a range that admits an earlier version or has a prerelease part.

The `hidden_when` member of a selection route is in version 0.1.7. It lists conditions on the
request: each names a place in the request's message and the strings, booleans or integers that
place may hold. A request that meets every condition starts a thread that the terminal never shows,
so the host does not take the thread its reply names as the one the terminal is in. A route with no
`hidden_when`, or an empty one, means what it meant before. A package whose table states the member
declares `"sdk_range": ">=0.1.7, <0.2.0"`, and the package check refuses a table that carries the
member under a range that admits an earlier SDK version. It refuses the table under a range with a
prerelease part (`>=0.1.7-alpha, <0.2.0`, `>=0.1.7, <0.2.0-rc.1`) as well, because it cannot decide
such a range: state the range with release versions only. A condition's place begins with the
table's `params` member, since the host reads it in the request's parameters. The package check
also refuses a table whose route states more than eight conditions, whose condition names a place
of no segment, of more than eight, outside `params` (a place in the reply, or the request's
`method`), or of `params` alone (an object, which no value a condition lists equals), or whose
condition lists no value or more than eight, with a finding of its own: such a table is never read
as one that states no condition. Those three bounds, eight conditions, eight segments and eight
values, do not change within SDK 0.1.x. A request of a route that states conditions whose `params`
is not an object is neither hidden nor a selection: the host does not take the thread its reply
names, and what the terminal is in stays unknown until a selection that the terminal asks for after
it is adopted. Only the server's refusal of such a request, or a frame that never went, ends that
sooner and leaves the binding as it was; a success reply, a reply the host cannot read and a lost
outcome do not. A notification of such a method changes nothing.

Independent of `hidden_when`, the host no longer holds rich work back while the terminal's request
to leave a conversation other than the bound one is in flight, and no longer holds it when such a
request is lost, unless a selection is in flight or its reply is kept: that selection may be the
conversation the leave names, so the leave stays in order with it. That applies to every table, a
table with no conditions included.

A host tests a package's `sdk_range` before it reads the package's connector table or presentation,
and refuses a package whose range excludes its SDK version with that finding alone. A host built
before this order reads the connector table first, so it reports a table it cannot read, and then
the range. Either way a host on an earlier contract refuses the package and does not guess at the
new members. The package's connector then does not run: for the Codex package, Codex runs as typed
with no gateway until a package the host admits is active, and a terminal session that started
meanwhile keeps running without it: the person starts a new terminal session. Which members arrived at which SDK
version is listed in `arrivals` in `packages/plugin-sdk/schema/package-contract.json`.

The examples use the Claude Code Channels surface. Claude Code relays a tool approval as
`notifications/claude/channel/permission_request` with `params.request_id`, and it reads the answer
as `notifications/claude/channel/permission` with the same `params.request_id` and a
`params.behavior` of `allow` or `deny`.

## Where an answer goes

`connector.json` carries a `decision_destination`. Every table has the member. A table that answers
nothing writes `"decision_destination": null`, and a table that leaves the member out is refused.

```json
"decision_destination": {
  "answers": "channel.permission-request",
  "method": "channel.permission",
  "request_id_path": {
    "segments": [
      { "type": "member", "name": "params" },
      { "type": "member", "name": "request_id" }
    ]
  },
  "decision_path": {
    "segments": [
      { "type": "member", "name": "params" },
      { "type": "member", "name": "behavior" }
    ]
  },
  "decisions": [
    { "decision": "allow", "value": "allow" },
    { "decision": "deny", "value": "deny" }
  ]
}
```

| Member | What it says |
| --- | --- |
| `answers` | The routed method whose requests this destination answers. A message of this method is a pending approval. |
| `method` | The routed method that carries the answer. |
| `request_id_path` | Where the answer repeats the identifier of the request it answers. |
| `decision_path` | Where the answer carries the decision. |
| `decisions` | Each decision a person can make, and the exact value the application reads for it. |

The validator refuses a destination as `connector_table_invalid` unless all of these hold:

- `method` is routed `host_to_upstream` or `bidirectional`, and classified as a `mutation`.
- `answers` is routed `upstream_to_host` or `bidirectional`, and not classified as `unsupported`.
- The table matches responses by identifier (`matching_id`), and `request_id_path` is that
  identifier path. An answer is a response to the request it answers, so it carries the identifier
  where every response does.
- Both paths are one to eight member names. Neither meets the other or the table's method path, and
  the method path names no array element either.
- `decisions` has one to 24 entries with no decision twice and no value twice, and each value is 1
  to 256 bytes with no control character.

The table says which requests are approvals and which decisions they offer, and it writes the
answers. Interpreting a native request and answering one are separate grants, so a package whose
table declares a destination requests both `approval.decode` and `approval.respond`. Either one
missing is `effect_without_capability`.

### What an answer is

`ConnectorManifest::answer` writes an answer from the table and nothing else. It takes the method
the pending request arrived as, spelt the way the wire spells it, the identifier the table read from
that request, and a decision. Given this request and the decision `deny`:

```json
{
  "method": "notifications/claude/channel/permission_request",
  "params": { "request_id": "abcde", "tool_name": "Bash" }
}
```

it writes this answer:

```json
{
  "method": "notifications/claude/channel/permission",
  "params": { "request_id": "abcde", "behavior": "deny" }
}
```

It refuses a request of any other method, a decision the table does not map, an identifier that is
not a JSON string or number, and a table with no destination. The identifier goes back exactly as it
arrived and the value comes from `decisions`, so a caller supplies neither.

## An answer that is a response

A table of an application server may read the answer to an approval as the response to the request it
asked, with the request's own identifier and one member of the result that carries the decision. It
says so with a `decision_response` member instead of a `decision_destination`, and the table answers
one way. A table with a response leaves `decision_destination` as `null`.

```json
"decision_response": {
  "answers": [
    "item.command-execution.request-approval",
    "item.file-change.request-approval"
  ],
  "result_member": "decision",
  "decisions": [
    { "decision": "accept", "value": "accept" },
    { "decision": "accept-for-session", "value": "acceptForSession" },
    { "decision": "decline", "value": "decline" },
    { "decision": "decline-and-stop", "value": "cancel" }
  ]
}
```

`answers` lists one to eight routed methods that the application sends and that the table does not
classify as unsupported. The answer to one is `{"id": <the request's id>, "result": {"decision":
<the value>}}`, written from the table alone. Each decision maps to its own value, and the table
matches responses to requests by the identifier they repeat. The member needs the table's `messages`
member, and it must not name one the table reads a message by. A package whose table declares it
needs `approval.decode` and `approval.respond`, and its answer action is the `decision_destination`
implementation, whose choices the response maps.

## What the host reads from a stream

An `observation` member says where the messages of an application server name the conversation and
the turn the terminal is in:

```json
"observation": {
  "selections": [
    { "method": "thread.start", "thread": { "segments": [
      { "type": "member", "name": "result" },
      { "type": "member", "name": "thread" },
      { "type": "member", "name": "id" } ] } }
  ],
  "leaves": [
    { "method": "thread.closed", "thread": { "segments": [
      { "type": "member", "name": "params" },
      { "type": "member", "name": "threadId" } ] } }
  ],
  "turn_started": { "method": "turn.started",
    "thread": { "segments": [{ "type": "member", "name": "params" }, { "type": "member", "name": "threadId" }] },
    "turn": { "segments": [{ "type": "member", "name": "params" }, { "type": "member", "name": "turn" }, { "type": "member", "name": "id" }] } },
  "turn_ended": { "method": "turn.completed",
    "thread": { "segments": [{ "type": "member", "name": "params" }, { "type": "member", "name": "threadId" }] },
    "turn": { "segments": [{ "type": "member", "name": "params" }, { "type": "member", "name": "turn" }, { "type": "member", "name": "id" }] } },
  "request_resolved": { "method": "request.resolved",
    "request_id": { "segments": [{ "type": "member", "name": "params" }, { "type": "member", "name": "requestId" }] } }
}
```

A selection is a request of the terminal's, and the path names the thread in its success reply, from
the root of the reply. A leave is a request of the terminal's or a notification of the application's
that ends the conversation it names. The turn and the cleared request are notifications of the
application's. Every method is one the table routes the way the message travels, a path begins with
the member the table names for that kind of message (`result` for a reply, `params` for the rest),
and a method has one role. A table lists at most eight selections and eight leaves, needs its
`messages` member, and matches responses by identifier.

The package declares places and the host does the reading. A package cannot say that a conversation
changed, and the host never takes one from prompt text or timestamps.

### The agent's own words

An `agent_message` member of the observation names the one notification that reports a completed
item with its whole text:

```json
"agent_message": { "method": "item.completed",
  "when": [{ "place": { "segments": [{ "type": "member", "name": "params" }, { "type": "member", "name": "item" }, { "type": "member", "name": "type" }] },
             "values": ["agentMessage"] }],
  "thread": { "segments": [{ "type": "member", "name": "params" }, { "type": "member", "name": "threadId" }] },
  "message": { "segments": [{ "type": "member", "name": "params" }, { "type": "member", "name": "item" }, { "type": "member", "name": "id" }] },
  "text": { "segments": [{ "type": "member", "name": "params" }, { "type": "member", "name": "item" }, { "type": "member", "name": "text" }] } }
```

The method reports every kind of item: a person's message, a command's output, a reasoning item and
a tool's result arrive on it too. `when` lists conditions on the notification, as a selection
route's `hidden_when` does, and only an item that meets every one of them is the agent's message;
an empty list picks every item the method reports. The three places are strings inside `params`,
and they do not overlap. No text is joined from parts: a table that routes only the parts of a
message states no such member and gives no words.

The host checks that the method travels from the application to the host alone and that the table
classifies it an observation, that a method has one role, that at most eight conditions each name a
place inside `params` and list at most eight values, and that the table also selects a thread and
routes both the start and the end of a turn, so that a thread is bound to read the words of. The
publisher of a qualified table is trusted to say which place holds the agent's words: a signature
shows where a table came from, not what a place means.

The words the host keeps are served to no component. The notification they come from is offered as
every frame the table lists is: to a component of the package whose table routes it, where that
component holds the observation grant and the semantic stream, and to no component of another
package; a component of any package that holds the terminal stream sees the words on the terminal
as the terminal shows them. A frame of this route taken in while privacy mode is on, or in a turn
that crossed a change of it, is private: the host marks the binding of the component it is offered
to as handed something made in privacy mode (the event the component gets carries no mark), and
keeps nothing of the frame for a replay.

## What the host writes for its own operations

An `operations` member says how the application's protocol spells a prompt, a steer and a
cancellation, so that the host can write them and a package cannot make it send anything it did not
qualify:

```json
"operations": {
  "prompt_submit": {
    "method": "turn.start",
    "params": {
      "threadId": { "$": "thread_id" },
      "input": [{ "type": "text", "text": { "$": "text" } }]
    },
    "reply_turn": { "segments": [
      { "type": "member", "name": "result" },
      { "type": "member", "name": "turn" },
      { "type": "member", "name": "id" } ] }
  },
  "turn_steer": {
    "method": "turn.steer",
    "params": {
      "threadId": { "$": "thread_id" },
      "expectedTurnId": { "$": "turn_id" },
      "input": [{ "type": "text", "text": { "$": "text" } }]
    }
  },
  "turn_cancel": {
    "method": "turn.interrupt",
    "params": { "threadId": { "$": "thread_id" }, "turnId": { "$": "turn_id" } }
  }
}
```

A hole is a whole value, `{"$": "thread_id"}`, `{"$": "turn_id"}` or `{"$": "text"}`, and the host
fills it with a JSON string. The fourth hole, `{"$": "attachment_path"}`, belongs to the `item` of an
attachment route and is allowed nowhere else. A prompt needs the thread and the text, a steer the
thread, the turn and the text, and a cancellation the thread and the turn. Each method is one the table routes from the
host to the application and classifies as a mutation, and no two operations share one. A template
nests at most eight levels, holds at most sixty-four values, and its literals are at most 256 bytes
without control characters. `reply_turn` is a path inside the table's result member. The table
needs its `messages` member. An operation a table does not declare is one the host does not send.

The `prompt_submit` operation can also state `attachments`, which says where a prompt's files go:

```json
"attachments": {
  "into": { "segments": [{ "type": "member", "name": "input" }] },
  "item": { "type": "localImage", "path": { "$": "attachment_path" } }
}
```

`into` is a path of member names, with no index, to an array that the operation's `params` already
holds. `item` is an object that holds the hole `{"$": "attachment_path"}` once and no other hole.
For each file the host appends one copy of `item`, in the order the person attached them, with the
hole filled by the path of the file under the host's grant. It writes nothing else about a file, and
the array keeps what it held. `item` counts one level below the array, so the path to the array and
`item` together nest at most eight levels, and the values of `item` count toward the template's
sixty-four. A prompt does not need `attachment_path`: a prompt with no file is written as before. A
manifest that declares an attachment contribution with `insertion` of `upstream_upload` needs a
table whose `prompt_submit` states `attachments`, since no other route sends a file with a
prompt.

## The action that answers

An action answers through the destination with the `decision_destination` implementation:

```json
{
  "id": "approval.answer",
  "label": "Answer",
  "effect": "approval.respond",
  "implementation": { "type": "decision_destination", "decision": "decision" },
  "parameters": {
    "parameters": [
      {
        "name": "decision",
        "kind": {
          "type": "choice",
          "choices": [
            { "id": "allow", "label": "Allow" },
            { "id": "deny", "label": "Deny" }
          ]
        },
        "label": "Decision",
        "required": true
      }
    ]
  },
  "description": "Answer the tool approval the session is waiting on",
  "confirmation_required": false
}
```

It is the only declarative implementation that produces `approval.respond`. An `upstream_method`
action cannot answer an approval, and it cannot send the destination's method under another effect
class either: sent with free parameters, an answer would reach whichever request its bytes happened
to name.

The action declares exactly one parameter, the required choice that `decision` names, and the
destination maps every one of its choices. No choice parameter anywhere offers one identifier twice,
because a call names a choice by its identifier alone. The only right an answer needs is
`agent.approval.respond`, whatever its label says.

A control may narrow the decision to a single choice. That is how a package draws separate Allow and
Deny buttons for one action.

## The call names the request

`plugin.action.invoke` carries `resource_id`, the pending resource an `approval.respond` action
answers. Every other action sends `null`, and the member is always present.

`ActionDeclaration::check` refuses an answer without a resource, a resource on any other action, and
a decision the action does not offer. `ActionDeclaration::decision` reads the chosen decision from
the call.

The host checks the named resource before it marks anything. The resource must be one the host
holds, it must belong to the application instance the call targets, it must still be pending with
its deadline not passed, it must have a recorded interpretation, and everything the claim rechecks
must still hold. A paired device is also refused a resource its grant's history does not reach, and
that its grant does not name while it can still be decided, as one the host does not hold. Each
refusal is a rejection with a receipt: an unknown resource is `STALE_SESSION`,
another instance's is `PERMISSION_DENIED` and an answered one is `QUESTION_RESOLVED`.

The upstream identifier never comes from the caller. It is the one the host recorded with the
resource when the request arrived.

After these checks the call is admitted as the answer it is: its one transmission is reserved before
anything is marked, and it goes out on the connection the request arrived on, written as the verdict
the table maps. Its result names the action and says that the verdict was written on the connection; it does not say what the application did with it. A call
refused by any check leaves the request pending for another answer, such as the one a person gives
in the terminal.

## Showing a control for one request

Two visibility terms ask about approvals:

```json
{ "op": "flag", "flag": "pending_approval" }
{ "op": "pending_approval_for", "request_id": "abcde" }
```

The flag holds while any approval is pending. `pending_approval_for` holds while the named upstream
request is pending, and it is false for an identifier that names no pending approval. It has no form
without an identifier. The flag holds exactly when at least one request is pending.

A document drawn for one request names it with `pending_approval_for`, and its controls go away as
soon as that request is answered, even while others wait. A package's own `presentation.json` is
written before any request exists, so its answer controls use the flag and the grant:

```json
{
  "op": "all",
  "terms": [
    { "op": "grant", "right": "agent.approval.respond" },
    { "op": "flag", "flag": "pending_approval" }
  ]
}
```

A client that draws such a control beside a particular request must bind the press to that
request's resource and send it as `resource_id`. It never answers whichever request happens to be
current when the button is pressed. Visibility grants nothing either way: the host checks the named
resource again when the call arrives.

A client that has not been told which requests are pending treats `pending_approval_for` as unknown
and hides the control.

## A complete package

The example connector package in `fixtures/plugins/valid/example-connector/` has every part: an
approval route pair, a destination, the two approval capabilities, an answering action and a group
with Allow and Deny controls. It validates cleanly, and
`crates/kr-plugin-sdk/tests/approval_contract.rs` breaks it one declaration at a time to show each
refusal.
