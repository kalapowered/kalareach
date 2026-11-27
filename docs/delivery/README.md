# Notification delivery

A KalaReach host decides that something wants a person, writes that down, and then tells a
destination about it. This is how the second half works: what is sent, what is never sent, what
happens when nobody answers, and what a person is told afterwards.

## The event comes first

The host records the underlying event before it produces a notification from it. Not beside it, and
not afterwards: the delivery journal holds a row for each event it has taken, and a notification
row names one of those rows through a foreign key. A notification for an event nothing has taken
cannot be written at all.

Taking an event and producing from it are two separate transactions, on purpose. A host that stops
between them comes back with the event and no notification, which is the safe direction: the person
can still see the pending work on the host. The event row carries the notice it was taken with, so
the next pass finishes what the last one started rather than skipping an event whose cursor has
already moved.

## What feeds the journal

The environment's attention store decides that something wants a person and offers the decision as
an announcement. The daemon takes announcements on every pass, whether or not a transport is
attached. For each one, it commits the events and the consumer's cursor to the delivery journal in
one transaction, and only then tells the store it has them. If the daemon stops between the commit
and the settlement, it is offered the same announcements when it restarts, and the event keys absorb
them: one announcement is one event and one set of notifications. If the daemon stops before the
commit, nothing is lost, because the store still holds what was never settled.

The host's pairing outbox feeds the journal the same way. A completed pairing is an event of its own
kind, named by the invitation the device paired through and by the device it created, and its cursor
is the outbox row's sequence, kept in this journal under a consumer of its own. The outbox removes
nothing and holds no registration for it. Each pass reads the rows past the journal's cursor,
commits the events and the cursor in one transaction, and produces from them at once. Every
destination the notice's audience admits, except the device that paired, is told, by this pass or
by the next one after a stop, because the event's key names that device. The event is dated and expires from the moment the
pairing committed, not from the moment it is produced, so a journal that starts again at the
outbox's first row takes the old pairings and sends none that is more than four hours old.

Producing is a separate step that reads the notice the journal holds for each event. A pass that
fails while it produces is finished by the next pass, without a restart.

Some announcements are taken and produce nothing. One about a session the daemon is still closing is
held back until the closure is read to its end, because its condition ends with the session; so is a
pending question or approval that names a session being closed. One routed to the input lease holder
is not for a destination of this host. One decided under another privacy generation than the one in
force is never sent. The store stamps each decision with the generation it was made in and keeps the
stamp through a quiet-hours hold and its release, so a decision made while privacy mode was on is
dropped when it is taken once the mode is off, and so is one kept across a private period, however
long quiet hours held it. A decision that quiet hours hold over one not yet taken keeps that one's
time and stamp, and each of the two is produced only while that stamp's generation is the one in
force when the feed takes it.

## What travels, and what does not

A notification carries four things: an opaque identifier, a sealed preview, an expiry, and a
collapse identifier.

The **alert** a locked screen shows is one of six fixed sentences. There is no field anywhere for
text a producer supplies, so a command line, an approval argument or a project name cannot reach a
provider's logs by mistake.

The **preview** is sealed to the destination device's `notification_preview` key and to no other
key. That key is registered, and rotated, through the device's own authenticated channel with
`device.preview_key.update`, with a purpose and a revision, and it is a different kind of key from
the one that opens mailbox records, archive key wraps and recovery bundles. A device that turns previews off stops receiving the recipient key on
future notifications; the generic alert still arrives.

A registration is one action with one answer. The host keeps the answer with the action, so a device
whose answer was lost asks again with the same action and is told what it was told the first time,
even after a later rotation; a new action carrying an old revision is refused. The delivery journal
takes a registration before the device directory does, and a host that stopped between the two
finishes the directory's half from the journal when it next starts. The registration carries the
admission it was served under. The journal asks it again inside its own write, after every wait for
another writer. The directory asks it again only when the journal wrote nothing, because a
registration the journal took has already taken effect.

The **collapse identifier** groups notifications about one thing so the newest replaces the older on
the device. It is a keyed digest of what the host groups by, under a secret only the delivery
journal holds, so two equal values tell a provider that they group and nothing about what they
group.

## A paired device becomes a destination

Pairing records what a device is: its grant, its notification-preview key and its stored-envelope
key. It does not make the device a place to send notifications, because delivery also needs the
authorisation the device's installation holds at the push gateway. The installation obtains that
authorisation and its delivery credential from the gateway, then hands the credential to the host
with `device.push.register` over its paired connection. The call names no device: the host acts on
the device the connection authenticated as.

The host does not take the device's word for the credential. Before it keeps anything it checks
that the credential names the KalaReach push gateway or one the host's configuration lists (see
"Gateways the host delivers through"), lasts no longer than thirty days, has not
expired, was not issued more than five minutes ahead of the host's clock, and is for the device's
own installation: an installation is named by the hash of the key it authenticates with, and the
host recorded that key when it paired the device. It refuses an authorisation or an installation that another destination names, in
service or kept out of service as the name of what was sent to it, and an authorisation it is
revoking.

Then it asks the gateway two questions, outside every lock it holds. The first is a status question
about a notification that does not exist, under the bearer the device handed over. The gateway
checks the bearer first, so a success says the bearer belongs to an active authorisation that has
not expired. The second is the opening of a renewal, signed with the host's own key. The gateway
hands out a nonce for a record that names that key, whatever state the record is in, so a success
says the gateway holds a record under that identifier for this host. Nothing is renewed, because the
gateway renews only in the last week of a credential's life and in the hour after a renewal or a
re-issue.

Only the gateway's own answers count. A 200 whose envelope says it succeeded, names its `data`
(nothing, or an acknowledgement) and names no error confirms the bearer, and so does a nonce in an
envelope of the same kind. The gateway's own `UNAUTHENTICATED` to the first question and `FORBIDDEN`
to the second are final for that credential. A bare status, a missing route, a success with no
`data` or with an error beside it, and any answer that is not the gateway's say nothing either way,
and the device is told it may try again.

If the answer to the registration request was lost, and the device tries to register again with the
same action, after connecting again with the host, the following cases are possible: If the host
stored the answer (the registration took effect or was refused for good) the device is informed of
it again and the gateway is not asked again. If the host stored no information about the answer (the
answer was to try again later, or the registration attempt did not finish because the connection to
the host closed or the daemon stopped), the device is informed that the outcome of the registration
with this action is not known, so the device can try to register again, but with a new action. If
the first registration attempt is not yet finished, the device is informed that it should ask again.

Both questions come out of the gateway's allowances for this host, so the host rations them. One
device may have a credential confirmed three times in a burst and then six times an hour. A
registration that keeps the authorisation and installation of the destination in service and only
changes the choice of previews has an allowance of its own of the same size, so that changing the
choice does not spend what the next token refresh needs; its bearer is confirmed like any other, and
it spends the same nonce allowance below, so one device can spend the whole of the host's burst of
nonces between its two allowances. The status question comes out of the sweep's share of the
status allowance. The nonce comes out of the sixty
requests an hour that the gateway takes from this host for renewing and revoking together, where
every renewal and every revocation takes two, so all devices together may ask for six nonces in a
burst and six an hour, and only for a bearer that passed the first question. A device over any of
these limits is told to wait (`RATE_LIMITED`), and the gateway is not asked the question that
limit covers: a host that has spent its nonces has still asked the status question first.
A registration that replaces an authorisation also owes the gateway a revocation, which is two
requests more, outside these limits.

### What the phone does first

A person turns notifications on for one paired host, on the Hosts screen. The phone asks the system
for permission to notify (iOS `requestAuthorization`, Android 13 `POST_NOTIFICATIONS`) and for the
registration token its provider gave the installation. Only that choice asks the system's question:
the looks the application makes by itself never do. A refusal is a state in words and changes
nothing else. Stopping notifications later is the system's setting, and ending a destination is the
host's: a host ends it when it unpairs the device.

Before the phone proposes the token it writes a record that the native half owns and that holds no
secret: the registration identifier, the digest of the token, the gateway origin, the platform, the
state (`pending`, `answered`, `refused` or `expired`) and a deadline seven minutes away, two
longer than the gateway's five. A new registration replaces the record whole, and what becomes of an
answer is written only to the record of the registration it was for. A record past its deadline
reads as expired on every read, in whatever process reads it, because nothing runs a timer in a
stopped process. The phone
then sends `push.installation.register` and the gateway sends the challenge to the token as a data
message that carries `kr_challenge`, `kr_registration_id`, `kr_token_digest`, `kr_gateway_origin` and
`kr_expires_at_ms`.

The native receiver answers it: the Android messaging service, and on iOS the application
delegate's method for a push that woke the application. Both pass the message and the record to one
Rust function, `classify`, which holds no secret and says whether to answer. It says no when the
message is not a challenge, when no record is pending, when the record or the challenge itself has
expired, when the registration, the token digest or the gateway origin is not the record's, and when
a field is malformed. Only after a yes does the receiver read the installation's key and call
`sign`, which returns the answer and the signed request that carries it; the receiver posts that to
the origin the record names and moves the record to `answered` or `refused`. The function is reached
through JNI on Android and through C symbols on iOS, and it signs nothing but a managed-service
request and this answer. On Android the receiver hands WorkManager the answer as a safety net
before it posts, so a process the system ends in the middle of the post leaves a try behind;
WorkManager asks again inside the deadline when the post did not reach the gateway, and the
receiver takes the safety net back only when the registration has ended. On iOS nothing asks again:
the challenge is lost, the record expires, and the person tries again. Only a device shows the system waking the
application for a challenge: the simulator hands a push that only wakes the application to no
delegate, and the legs there call the delegate method themselves.

The companion's core waits by reading the record each half second. That is a read of a local file
and sends nothing. When the record says `answered` it checks that the phone is still paired with the
host the person chose, files the preview keys the receivers hold, connects to the host, asks the
gateway for `push.sender.issue` under the authorisation identifier the phone keeps for that host (a
new one the first time), and hands the credential to the host with `device.push.register` and the
preview key with `device.preview_key.update`. The host is reached before the gateway issues, because
an issue replaces the credential the host holds at once: a host that cannot be reached keeps the
one it has. The credential lives in memory between the issue and the registration and is never kept.
`device.push.register` carries whether the person wants previews, which is a choice made for each
host. A host told that it is off seals no preview and names no recipient key in its notifications.
Changing the choice for a host that is on repeats the connection, the issue and the registration,
under the same authorisation identifier and with no new token proposal and no challenge.

The receivers read the keys that open a preview from a store that nothing else is put in: this
phone's preview seed, and the preview public key of each paired host whose previews are on. The
application replaces the whole set each time it changes, so a host whose previews are off or that
the person forgot is out of it, and the seed is in it only while a host that may use it is. On
Android the store is one sealed item in a directory of its own beside the secure store, which
separates files and not processes, and on iOS it is items in the shared keychain group the
extension reads.

Every step can be repeated. A lost answer, a restart or a changed token is mended by starting again
from the proposal or the issue under a new action. Issuing again under the same record identifier
gives a fresh bearer at the next revision, the host keeps the higher revision and owes the gateway no
revocation, and one authorisation stands. The application looks at where notifications stand when
it starts, each time it comes to the front on whichever screen, and when the network changes. The
record keeps, for each host, the digest of the token the registration that last turned the host on
proposed, so a look finds a changed token by comparing it with the token the provider holds, and
not by being told, whenever the token changed and whatever the application was doing then. A host
that is on with another digest, or with none, stays on until a look compares, and then the phone
repeats the sequence for it. A run writes the host on only when it has read the token again, after
its registration, and found the one it proposed: when the provider holds another token, or a look
saw another while the run's read was on its way, the run goes round again, and when it cannot read
the token it stops for a retry. A change after the run's last read waits for the next look. The
phone also repeats the sequence, once a minute at most, for a host that stopped for something the
person or the network could mend. The phone keeps one record of the registration it waits for and the gateway one pending attempt, so
registrations for several hosts go one at a time. A provider makes its registration token a moment
after the person agrees, and the phone waits up to twenty seconds for it before it stops and says
so.

Each receiver opens a sealed preview with one Rust function (`companion-preview`), which Android
reaches through JNI and the iOS extension links as a static library of its own. It is given the
envelope as the gateway sent it, this phone's preview seed, the sending host's public key and the
generic alert the message is shown with. It opens the envelope only if the routing outside it
matches what the seal authenticated, the two key identifiers inside it name the keys that opened
it, it has not expired, and the alert it repeats is the one shown. It answers the text to show or the
name of the check that refused, never anything the preview held. The generic alert stands for a
preview that does not open, for one from a host this phone holds no key for (`sender_unknown`), for
one sealed to a key this phone does not hold, for one read before the first unlock, and for one that
opens to no text (`empty_preview`). The seal holds text only for the sentences the host raises
itself; what a session said is not in it, so a session's question opens to nothing and keeps the
generic alert. Android receives a data message, which the gateway sends at high priority for every
push because a normal-priority one waits for an application that is not in front, and shows the
notification itself, under the identifier the host gave it and with a tap that opens the attention
screen. On iOS the system shows the alert, the notification service extension replaces its body when
a preview opens, and a tap is routed by the notification delegate, which is set before the launch
ends.

### What neither question shows

The gateway's answers do not tie the bearer to a sender record or a sender record to an
installation. The identifier of the authorisation, the installation, the expiry and the revision in
the credential are the device's word, checked only against what the host knows of the device: its
own installation, the origin and the thirty days.

That leaves one thing a device can do. Before another device registers, it can offer a bearer valid
for its own installation together with the other device's sender record identifier. Both questions
pass when both authorisations name this host: the bearer is active, and the gateway holds a record
under that identifier for the host's key. The host then holds the other device's authorisation
under the first device's destination. While that destination names it the other device cannot
register it, and when the destination is replaced, removed, or its device unpaired, the host asks
the gateway to revoke it.

It needs the other device's identifier, a 128-bit UUID its installation chose that no host method
returns, so only a leak of it makes the attack possible. The fix is not in the host alone. The
gateway's answer to the first question has to name the sender record a bearer was issued for, and
the host then refuses a registration whose claimed record differs. Until the gateway says it, the
host cannot tell the two apart.

A bearer for another authorisation is found at the first delivery, which the gateway refuses. The
host's renewal repairs that only for the same installation, and only in the last week of the
credential's life or in the hour after a renewal or a re-issue. Otherwise the device's installation
has to obtain a new authorisation and register again.

### Keeping the credential

The destination is named by the device's identifier, and its rule names the device's own grant. It
is written first, with a note that the host owes the gateway a revocation of the authorisation the
destination sent under before, if it was another. Then the credential is kept. A host that stops
between the two, or whose secret store refuses the second, has a destination with no credential,
which delivers nothing until the device registers again, and never a credential nothing names.
While the credential is not yet held, a notification for the destination settles as revoked. A
device that registers again keeps the state of its preview-key rotation.

The credential is kept in the host's secret store, beside its other secrets, and in memory, and
never in the delivery journal. Every renewal is written to the store before memory, so a restart
finds the bearer the gateway last issued. A write the store refuses is repeated on the next round
of questions, because the bearer it would have kept is the only one the gateway takes. A credential
past its expiry is loaded too, because renewal needs only the authorisation, the gateway and this
host's key. A stored item this build cannot read, or that is another authorisation's, is reported
and not used. The start removes it if the store lets it, and goes on if the store does not. Nothing
loads the item, and a daemon that stopped for it would deliver to nobody.

The gateway keeps one bearer for an authorisation. A renewal replaces it, and so does an issue by
the device's installation, and the host learns of the first from the gateway's answer and of the
second from the device. The two can be in flight together and arrive in either order, and the order
they arrive in says nothing of the order the gateway made them in. The gateway adds one to the
record's revision with each renewal and each issue, so when the credential held changed while the
other was on its way, the host keeps the one with the higher revision: a registration leaves a
newer renewal in place, and a renewal that comes back late leaves a newer registration in place. A
renewal that finds nothing changed since it was asked is the gateway's latest by construction and
is kept whatever the held credential claims. The revision on a credential a device hands over is
the device's word. A device that lies about it can decide that race for its own destination, which
costs it a retired bearer and one renewal to replace it, which is two of the host's sixty requests
an hour, and the next renewal asked for with nothing changed meanwhile replaces it.

A rejected token takes the destination out of service. The destination keeps its rule and its
credential, across a start too, so the host can still ask the gateway what became of what it sent
and to delete what it holds, and the credential is renewed as any is. An unpairing or a removal
leaves the destination no rule, and the next start removes its stored credential. After the host's
first renewal the phone's copy of the bearer is dead too, so the phone issues again before it
registers.

A renewal the gateway refuses or does not answer is asked for again after five minutes, then ten,
doubling to an hour. A credential's expiry is the device's word, and one that says it is due while
the gateway holds a longer life is refused at every ask, and so is one that says it has already
expired, or a record the gateway has revoked. Each ask is two requests of the gateway's sixty.
Asked at every round of questions it would cost twenty-four requests an hour for as long as the
credential lasts, and sixteen more for every notification that waits on it; with the wait it costs
eight in the first hour and two an hour after that, expired or not. A new bearer from the device
opens the hour after an issue in which the gateway renews again, so the renewal that follows can
succeed; the same bearer handed over again opens nothing.

A renewal that fails does not hold a notification back while the bearer held still works. The
gateway has not refused it, and it works until its expiry, so the notification is sent under it and
the host goes on asking for the renewal after its wait. What is presented is what is held after the
renewal returned, and only if it has not expired by the clock then: the renewal waited on the
gateway, and the authorisation can have been let go of or given a new bearer meanwhile. A bearer
the gateway refused, one past its expiry, and a question about what became of a notification whose
bearer is inside its renewal window are renewed first, and wait for it. While the host waits out a
refusal, the notification stays pending and is looked at again every few seconds. A look asks the
gateway nothing, uses no attempt, and takes nothing from the host's allowance for status questions,
so the wait costs the notification none of its eight. It goes out as soon as a renewal succeeds,
which a new bearer from the device makes possible and does not guarantee: the gateway can still
refuse the renewal or not answer, and the notification then goes on waiting. An attempt is spent
only when the gateway is asked and refuses or does not answer. A notification that expires before
the renewal comes expires; it is never sent late.

### Unpairing

Unpairing a device ends its destination. The daemon writes down that it owes the gateway a
revocation of the authorisation behind it, removes the destination, and forgets the credential held
for it, in memory and in the secret store. It asks at once and then every few minutes, further apart
each time. The debt ends when the host has let go of what it kept of the authorisation and one of
these is true:

- the gateway has revoked the authorisation;
- the gateway has refused the opening of the revocation with `FORBIDDEN`, which it gives for an
  authorisation it holds none of for this host's key;
- thirty days and a few asks have passed.

While the secret store still holds the item the debt stays owed, whatever the gateway says. The debt
is the only record that the item is not to be kept.

Any other answer, a bare status, a refusal that is not the gateway's own or a success whose record
is not this authorisation's, revoked, leaves the revocation owed. The debt survives a restart, and a
start forgets whatever the secret store still keeps of an authorisation a debt names, so a stop
between ending a destination and deleting its item leaves nothing behind. A device revoked while
the daemon was down, or whose grant the host has found to have run out, has its destination ended
the same way at the next start. A grant that runs out while the daemon is up ends the destination
when the host finds it: the next notification that asks about the device, or the watch over the
paired devices, which looks every five minutes at each destination that still has a rule and asks
where its device's grant stands. The watch reaches a destination the provider rejected the token
of, which nothing is delivered to and whose credential would otherwise be renewed for as long as it
was held, and it tries again an ending that failed: the expiry is on record by then, so nothing
else would. A device record that cannot be marked revoked ends the destination all the same, before
the unpairing answers with its error. A destination that already received a notification stays in the
journal, out of service and with no rule, as the name of what was sent to it.

### Gateways the host delivers through

A credential names the gateway that issued it, and the host sends every notification, status
question and renewal under it to that origin. The host therefore allows two kinds of origin: the
official gateway, which is always allowed, and the ones listed in the `push.gateways` setting of its
configuration document (`docs/host/README.md`; `kr host push-gateways` writes it). Nothing else is
allowed, and a device cannot change that by naming an origin in a credential.

The host checks the set in three places.

- A registration is checked before the gateway is asked about the credential, and again when the
  registration is written, under the lock that the retirement below takes. A registration is
  therefore written before the list moves and then retired with the rest, or refused after it.
- The store of held credentials returns nothing for an origin outside the set. A notification, a
  status question, a request to forget and a renewal for such a credential do not start, and a
  notification settles as revoked, as it does for a destination with no credential.
- Every exchange under a bearer (a post, a status question, a request to forget, a renewal, and the
  confirmation of a registration) is made through the same set when it starts. A request that
  starts after a gateway was taken out never leaves the host. A request that started before it is
  carried out. An exchange of two requests, a renewal (a nonce, then the renewal) or the
  confirmation of a registration (a status question, then a nonce), is checked at each request: the
  gate refuses the second one after a removal, so such an exchange ends there. A request still
  waiting for its connection when the gateway is taken out can leave the host up to about ten
  seconds later, which can be after `kr host push-gateways` has said the list is in force: the
  transport waits five seconds for a connection and tries once more. One already written ends
  within twenty seconds, the longest the transport gives one exchange.

A revocation is the one request that still goes to a gateway that was taken out. It carries no
bearer and no notification, and it is how that gateway is told to end what it issued.

An authorisation is named by its identifier alone, so the host refuses a credential whose
identifier it holds for another gateway, and a credential for an authorisation it is revoking.

#### Taking a gateway out of the list

The host takes the document's list whenever it puts the document into force: when a command asks
it (`kr host push-gateways` does, and so do `kr doctor` and any command that asks the host about
itself), and at its start. For every credential it holds for a gateway that the list no longer
allows, it then does what unpairing does, in the same order. It writes down that it owes the gateway
a revocation, at the origin the credential names, and then forgets the credential from memory and
from the secret store. It asks for the revocation at once. The destination stays, because its device
is still paired and its preview keys stay. It holds no credential, so its notifications settle as
revoked until the device registers again through a gateway the host allows. The authorisation it
held before cannot be registered again while the revocation is owed.

The debt is the one unpairing writes, in the same table of the delivery journal, and it is asked for
the same way: at once, then again further apart each time, up to every six hours, and across
restarts. It differs in when it ends. While the gateway is out of the list the debt ends only when
the gateway has revoked the authorisation or has refused the opening of the revocation with
`FORBIDDEN`, and it is never given up after thirty days. A gateway that never answers stays owed, at
one ask every six hours, and no command drops the debt. If the owner lists the gateway again, it is
an allowed gateway once more and a debt owed to it is given up as any other is: at an ask that gets
neither of those answers, made thirty days or more after the debt was written, after at least three
earlier asks and once the host has let go of the credential. The revocation is sent with the reason `Unpaired`, which is the one a revocation of this kind has;
the device is still paired. A later unpairing, or a new authorisation that replaces the one a
device holds, owes one more revocation at the official gateway once the debt has settled; that
gateway holds no such authorisation and refuses it, which ends that debt.

The list comes from the configuration document on disk, never from the copy of the accepted
document that the registry records. A document the host cannot use, and an absent one, leave the
list in force as it was, so a damaged file retires nothing. If the host cannot write a debt down,
it leaves that credential held and unusable, reports that the document is not in force, and tries
again the next time the document is put into force. A start over such a document stops. A start
that finds the document unusable, after a release that does not read the section recorded the copy
of the accepted document without it, starts with the official gateway only, and nothing is retired:
notifications for a device that registered through a listed gateway settle as revoked until the
document is usable and the host has put it into force. Such a host also makes no exchange with any
gateway until it is restarted over a usable document (`docs/host/README.md`), so delivery needs
both.

A document edited by hand takes effect the next time the host puts the document into force, as
every other value does; `kr host push-gateways` writes the setting and asks the host straight away.
A release that reads configuration level 6 ignores the section, registers a credential from the
official gateway only, and goes on using the credentials it holds. It reads the delivery journal,
so a revocation that is owed when the host is rolled back to it is asked for there: it does not
load a credential that an owed revocation names, it removes the item from the secret store, and it
asks the gateway at the recorded origin to revoke. It gives a debt up after thirty days and a few
asks. A removal
that no release that knows the section has put into force, because the document was edited and the
host rolled back before any such release ran, is not carried to the earlier release.

## Who may be told

A notification is built for a destination only when the recipient's grant reaches what the notice is
about, and the grant is read as it stands. A notice about sessions needs `session.view` over every
one of them. A notice about a workflow needs `automation.manage` under the grant the workflow itself
acts under. A notice about the environment needs `host.manage`; a completed pairing is one. Earlier history is opt-in: a grant
reaches what was first seen at or after its history cursor, or at or after the moment it began when
it has none. A notice outside a destination's reach writes no record, because it is not a refusal. A
destination with no rule, or one whose grant no longer stands, gets a refused record that says why.

A paired device's destination is named by the device's identifier, and its rule names a grant that
has to be the device's own. A rule that names another device's grant admits nothing, and neither
does a device that is no longer paired. The grant is found in the grant store and then in the
device's own record, where its revocation and its expiry are written. It is decided the way one of
the device's own requests is: on the continuous clock and on UTC, under the host's policy and under
the rights ceiling its configuration holds. A grant in the grant store that was issued to a device
is only as good as the device's own pairing. That pairing has to be in force too, on both clocks,
and it is read again once the policy's lock is held. A destination whose rule names a grant of the
grant store issued to a paired device is told nothing once that pairing has ended, as the device's
own requests would not be served either.

A paired device's destination asks the grant three times: when the notification is produced, when it
is claimed, and once more after the credential has been renewed, which can wait on the gateway. A
grant of the grant store that was issued to the device is read through two records, the device's and
then the grant's, and the grant is read last, because the daemon's unpairing withdraws the grants
issued to a device before it marks the device, and a read that comes last cannot be made stale by a
wait that follows it. A mark on the device's record that lands between the two reads while the
stored grant still stands is not found, and the daemon's own unpairing never leaves one. The last
asking comes before the send is admitted under privacy mode, which can wait for an exchange already
under way, and the notification's own deadline is read once more after that admission, just before
the send. A bound, a revocation, an unpairing or a narrower rights ceiling that lands after the last
asking is not caught: the notification is presented. What the grant reaches is digested with the
notification, so a change to it settles the notification as revoked rather than sending it.

An external destination asks three times: when the notification is produced, when it is claimed,
and once more after the send has read the destination's credential from the secret store, which can
take as long as the store does. A grant that ends, or a device that is unpaired, while the
credential is being read sends nothing. The last asking comes before the send takes the privacy
admission, and the notification's own deadline is read once more after that admission, just before
the send. A grant's bound that ends in that wait for the admission is not caught.

## Two sizes, measured rather than estimated

The preview text and the metadata sealed with it are bounded at 1,800 bytes before encryption and
padding. The complete provider payload is bounded below 3,500 bytes, and that figure is measured on
the document the gateway will send to the provider: the registration token, the platform block, the
generic alert and the preview re-encoded as a JSON string. The host does not hold the registration
token, so it reserves the largest one the protocol admits, which makes its own check stricter than
the gateway's.

Nothing multiplies one bound by a ratio to guess the other. When the built payload does not fit, the
detail moves into an encrypted object, and the preview carries a reference to
it. A destination with no key to seal such an object to has the notification refused, with the
reason recorded, rather than sent with its text cut out.

## The object a preview refers to

When the detail of a notification is too long to fit in the push, it moves into an object sealed to
the paired device's stored-envelope key, and the push carries a reference to the object in place of
the text. The device reads the object from its mailbox, so the object has to be there before the
device is told about it.

A host whose configuration document names a mailbox service places the object there as part of the
notification's own attempt. The attempt makes the checks it always made, and reads the deadline.
Then it places the object under an admission of the privacy generation the notification was admitted
under. The exchange can take seconds, so when it ends the host asks again whether the recipient
still holds the grant and reads the deadline again, and the push is sent under an admission of its
own. A change of privacy mode waits for a placement on the wire as it waits for a send. One that
comes in between takes the notification back, and the journal lists the notification among the
copies that left, because its detail may have. A grant that ended before the attempt leaves nothing
in a mailbox.

The mailbox service stores the object like any other item: it is encrypted and it is stored for no
more than a day. The mailbox service sees the key with which the request was signed, the key to
which the object is addressed, and the routing record (the key identifiers of the host and the
device, the payload type, the size and the expiry time), and the arrival time, but it does not see
the content of the object. The object's identifier is derived from the notification's identifier
with a secret known only to this host, so the identifier does not link the object to the push.
However, because the two have the same expiry time and arrive close together, a mailbox service
operated by the same party as the push gateway can match them.

Placing an object is safe to repeat, because the service recognises a second delivery of the same
envelope and stores one item. The mailbox is asked only while the notification has more life left
than the limit of its own schedule's waits, which is five minutes; one with five minutes or less goes
at once without its detail. If the service cannot be reached, asks for later or does not answer, the
push is not sent. It is tried again on its usual schedule, and not before the time the service
named. The push waits for the mailbox in the notification's first four attempts. The push goes at
once, without its detail, when the service asks for more than five minutes, when waiting would leave
five minutes or less before the notification expires, and at the fifth attempt if the mailbox still
cannot take the object, so that the gateway keeps at least the last three. Once a push has gone without its detail, a later attempt at it does
not ask the mailbox again. A service that refuses the object, because the device's mailbox is full,
is not waited for either. The notification is a person's alert, and the push is what brings the
device to read its mailbox, so it goes without its detail and its record says why. A host whose
document names no mailbox service places nothing and sends the push as it always did.

## Sending, and not sending twice

A notification identifier is 128 random bits, minted once. Every attempt presents the same request
bytes, so the gateway recognises a repeat and answers with the decision it already recorded.

- **Queued** means a provider accepted it for delivery. It does not mean displayed, read or
  executed, and nothing here treats it as though it did. Review state comes from host events and
  from what a client acknowledges.
- A **transient failure that never reached the gateway** is presented again, with an exponential
  backoff that is jittered and capped and that stops at the notification's own expiry.
- An **outcome nobody knows** is recorded as unknown and is not retried automatically. What can
  still resolve it is a question that carries the notification identifier and nothing else, on a
  route that answers from what the gateway recorded; asking cannot deliver the notification, and
  the request bytes go with the settlement rather than being kept for a second presentation. A
  question nobody answers resolves nothing: the record stays uncertain and stays listed.
- A **refused credential** is renewed rather than presented again, because presenting it again has
  the same answer.
- A **rejected token** takes the destination out of service until a native registration proves
  receipt again.

What a gateway answers is read by a decoder and never turned into text. An outcome records the
answer's status and this host's own words, and a refused renewal records the code the gateway named
only when it is one of a closed list this host holds. Nothing else the gateway says reaches the
journal or a log, however it is worded, because an answer that repeats what it was shown repeats the
bearer credential.

## Who sends, and when

The daemon sends on its own. Its start path runs recovery first: an attempt an earlier daemon left
on the wire becomes an outcome nobody knows, queued work whose authority has ended is taken back,
and every event taken and never produced from is finished. Nothing is delivered until recovery has
succeeded; one that fails is tried again before every pass. Then a pass runs every second. It takes
what the attention store has announced, produces from what the journal has taken, and claims and
sends whatever is due.

Every few minutes, on a loop of its own, the daemon asks the gateways for the revocations it owes,
renews delivery credentials inside their renewal window, so a credential is current before a
notification needs it, and asks about outcomes nobody knows. The questions about outcomes are
rationed: a bounded batch at a time, within a time limit, and a question that finds nothing waits
longer before it is asked again, so an old backlog cannot keep a newer notification from being asked
about. Each record waits from the moment its question fell due, first question or repeat, so a
stream of new ones cannot keep an older one waiting either. An old notification is asked about less
often, never dropped: the gateway keeps an answer for a time that runs from its own decision, which
the host cannot see.

The gateway allows each host 1,200 status questions an hour, and each installation the same, and it
counts them whichever loop asks: the pass asking about a notification the gateway is still retrying,
or the sweep over unknown outcomes. Each loop has a fixed share of its own. The pass may ask a burst
of 70 and then one about every five seconds; the sweep a burst of 30 and then one every twelve
seconds. Together that is at most 1,100 in any hour wherever the hour starts, and every question
about an installation is also one of the host's own, so the shares cover both limits. Neither loop
can spend the other's share, so a steady run of one kind of question never stops the other kind
being asked.

A question a share cannot cover yet is not put. A pass leaves that notification due and spends no
attempt on it; a sweep stops, and the records it did not reach keep their turn. A pass takes its
sends and its questions from the outbox separately, up to 32 of each, so questions left waiting
never hold a send back and a steady run of sends never keeps an older question from being asked.

Every exchange goes to an origin the delivery already knows. A notification, a status question and
a renewal go to the gateway the delivery credential names, which is the gateway that issued it; a
webhook message goes to the address its owner configured. Each origin is reached through the same
managed transport every other service call uses: HTTPS, no redirects, finite deadlines, a bounded
answer, and nothing sent again that may have arrived. A failure before a byte of the request was
written is the one failure that counts as "nothing was sent".

A renewal is two signed requests. The daemon asks the gateway for a nonce, then answers it with a
proof signed by the host key the installation named when it authorised the host, and receives a
fresh credential. The daemon holds credentials in memory and in the host's secret store, and renews
them; it never writes one into the delivery journal.

## Rate limits, and what a person is told

The limit on push is twenty in a burst and sixty an hour, per paired device's destination. The host applies no such budget to an external destination. The burst allowance refills over
a minute and the hourly allowance over an hour, continuously, so a clock boundary is not a second
burst. Excess notifications collapse into one attention update every five minutes.

Every request the host made is retained, including the ones that collapsed, and the suppression is
reported locally. A destination over its limit is a destination whose pending work is still visible
on the host.

## External destinations

External delivery runs on the host. Two things have to be true before any content leaves: the
destination is configured, and an explicit rule or grant admits the content. They are separate
facts, and writing down an address is not authority over session content.

**Recipients of an external message can read it.** Encrypted KalaReach routing does not change that,
and every message says so in its own text. The content is intersected with the recipient's own
authority, which is the grant the destination's rule names, read from the host's grants and
intersected with the host's current policy at the moment of asking: a grant that is revoked,
expired, not yet redeemed, issued for another environment, refused by the policy (an organisation
grant whose recipient no current member lease answers for, a personal grant on a host that is
exclusively organisation-managed, remote use past the offline-validity bound), or one whose rights,
after the policy and the host's configured ceiling, include nothing a notification can ask for
admits nothing. The host filter decides which interval of history the grant reaches, and the
producer checks that each line's session is one the grant covers. A line that fails either is left
out, and the message says how many were left out and why. A destination whose history starts at a
moment is told two of the reasons without a number: that items older than its history were left
out, and that items with no recorded time were left out. In the JSON document the `withheld` member
lists each reason with its count; for such a destination it lists those two reasons with the count
0, which means left out and not counted.

### Five kinds

| Kind | What the host sends | Who can read it |
| --- | --- | --- |
| Webhook | The composed message as JSON, POSTed to the address the owner configured | Whoever runs the service at that address, and anyone that service passes it to |
| Slack | The message as text, POSTed to the incoming webhook's address with Slack's formatting and link unfurling off | Everyone who can read the channel the webhook posts to, and Slack |
| Discord | The message as text, POSTed to the webhook's address with `wait=true`, no mention allowed and link embeds suppressed | Everyone who can read the channel the webhook posts to, and Discord |
| Telegram | `sendMessage` to the chat the destination names, as plain text with link previews off | Everyone in that chat, and Telegram |
| Email | A plain-text message submitted over TLS under the owner's mail account, to the address the destination names | Everyone who can read that mailbox, and every mail server that carries the message |

Whatever the kind, the message ends with the sentence that says anyone who can read its destination
can read it, and configuring a Slack, Discord, Telegram or email destination's credential answers
with the same fact in that kind's own words. A chat message is the host's own sentences, sent as text and never as markup the host builds:
Slack's `&`, `<` and `>` are escaped, Discord is told to ping nobody and to suppress link embeds, and
Telegram parses no entities and shows no link previews, so a name in a sentence cannot make Slack or
Discord notify anyone or make a service fetch a link preview. A service still shows what it
recognises in plain text: Discord its Markdown and its channel references (`<#id>`), and Telegram
`@name` mentions and web addresses. Discord takes 2,000 characters and Telegram 4,096, and a Slack message is
held well inside Slack's own limit; a longer message keeps its opening, says it was shortened, and
still ends with that sentence.

A webhook's status code never counts as "already delivered": a 2xx is delivered, a request for later
is nothing taken, and any other refusal, a 409 included, is a refusal. A webhook that deduplicates by
a delivery identifier receives one, under the header it names. The chat services read the same way:
a 2xx is delivered (for Telegram, a 2xx that says `"ok": true`), a 429 is nothing taken, any other
4xx is a refusal, and a 5xx is an outcome nobody knows. The request's address can hold the
credential, so a failure is recorded by what kind of failure it was and never with the transport's
own message, which names the address.

### Configuring and removing a destination

The owner creates an external destination with `delivery.destination.configure`, on the host's own
socket and nowhere else, and `kr destination` is the command that calls it (`docs/cli/README.md`).
The call names an identifier, the service (webhook, Slack, Discord, Telegram or email), where it
sends, a rule's name, and a grant. A webhook may also name the header it deduplicates by. The other
four take none, because none of those services recognises a repeat by an identifier the host
chooses. Those four send with a credential, which the call may carry.

Three checks come before anything is kept. The identifier is not a paired device's: that
destination is made by the device's own registration, and a configuration under its identifier
would take it over. The grant stands, which means it is found, redeemed, inside its bounds and not
revoked, it carries a right a notification can ask for (`session.view`, `automation.manage` or
`host.manage`), and a grant issued to a paired device is only as good as that device's pairing; it
is asked where the destination is written, under the locks a revocation of a grant takes, and
every pass asks it again. And a service that sends with a credential has one: the one in the call,
or the one already kept under the identifier, handed over with `delivery.destination.secret.set`.

A credential in the call is kept after the destination, and the two are not one write. The record
is written first, under the admission the journal asks once its lock is held, and it names the
stamp the credential will be kept under; the credential is kept only after the record stands. A
configuration that is refused therefore asks nothing of the secret store: a destination being
replaced goes on sending to where it was configured to send, under the credential and the grant it
had, and a first configuration that is refused leaves no credential kept. If the host stops
between the two writes, the destination is configured and sends nothing, because a pass sends only
with the credential its record names. If the secret store refuses the credential, the answer says
the destination may send nothing: usually the store holds no credential for it, but a store can
fail at its last step after it has written one, and then the destination sends. Handing the
credential over again repairs either case. Configuring under an identifier that is in use replaces
that destination. A webhook, which sends with none, takes away any credential kept for what it
replaced, once the new destination is written. If the secret store refuses that removal, the host
logs it and the configuration stands; the old credential stays in the store, and a later
configuration under that identifier, of the kind that credential is for and with no credential of
its own, sends with it.

The rule's name is a label; nothing selects a rule by it. The grant decides what the destination is
told, and every pass asks the grant again, so a destination under a grant that stops standing is
told nothing.

`delivery.destination.list` lists the destinations that have a rule: the paired devices' and the
owner's, with where each sends, the grant it is told under and whether it is in force. It carries
no credential kept in the secret store, and it does not say whether one is kept: a destination
whose configuration was written and whose credential was not is listed as in force and sends
nothing, and its records say why. A webhook's address is listed without its query and fragment,
which can carry a token; its path is listed as it was configured, and a path can carry one too.

`delivery.destination.remove` takes a destination away with the credential kept for it. What was
queued for it and not sent is taken back, and the answer says how many notifications that was, how
many had been sent once and now have an outcome nobody can settle, and how many attempts were
under way at that moment: each of those finishes and reports its answer, and the destination may
still receive the message. Removing a paired device's destination ends its delivery as unpairing
does, without unpairing the device. The host owes the gateway a revocation of the device's
authorisation, so the device's installation issues another before the device registers again, and
a device that registers again does not owe the revocation a second time.

### Credentials

A webhook's address is where it sends and nothing more. The other four send with a credential: a
Slack or Discord webhook address is itself a bearer secret (whoever holds it can post to the channel
it was made for), Telegram sends through a bot token, and email through a mail submission account. A
destination's endpoint is never a credential. For those four it names the channel a webhook posts
to, the Telegram chat (its number or a public chat's `@username`), or the email recipient.

The owner hands a credential to the host with `delivery.destination.secret.set`, on the host's own
local socket. A paired device cannot, whatever its grant, host management included: a credential
decides who reads session content, so handing one over is the owner's act at the machine. The host
checks that the credential has the shape its service issues (a Slack address on Slack's webhook
host, a Discord address on Discord's, a Telegram token, a mail account with a server, a port and a
plain sender address) and keeps it in its secret store under the destination's identifier: the
platform's own credential store, or the owner-only directory where there is none. The answer names
the destination, the kind, whether the credential is in force, and who can read what the
destination delivers. Nothing ever answers with the credential. It is never written to the delivery
journal, a log or an error, and a refusal of a malformed request says what shape was expected
without repeating anything the request carried.

A destination of one of those kinds is configured with its credential, or after one is kept, and
without a delivery identifier: none of the four services recognises a repeat by one. The journal
records a
random stamp in place of the credential, and the stamp is part of what binds a notification to its
destination. Storing a new credential under a configured destination changes that binding, so a
notification admitted while the old credential was in force is taken back at its claim rather than
sent with the new one, which may reach somewhere else. A pass reads the credential as it sends and
sends nothing when the credential it finds is not the one the destination was configured with.

The credential goes with its destination. Removing a destination deletes the credential first; then,
in one journal transaction, everything queued for the destination is taken back (revoked when
nothing was dispatched, recorded as an outcome nobody can settle when an earlier attempt was), an
attempt on the wire keeps its answer but can never be followed by another, and the record goes, or
stays out of service as the name of what was already sent. Configuring a webhook or a paired device
under an identifier deletes any credential kept there, so a destination configured under it later
cannot pick up a credential nobody gave it.

### Email

Email goes over TLS and nothing else: implicit TLS for an account set to it (port 465), STARTTLS for
one set to that (port 587). Over STARTTLS the host says `EHLO` and `STARTTLS` in the clear and
nothing more. A server that does not offer STARTTLS is not sent to, and neither is one that sends
anything between agreeing to TLS and starting it. The server's certificate is verified by the
operating system's own verifier, the one the managed HTTPS transport uses, and nothing turns that
off. The host signs in with AUTH PLAIN, or AUTH LOGIN where the server offers only that.

The request for submission departs the host using the same route as for the other service
connections. When the host's configuration names a proxy, this involves asking the proxy to open a
`CONNECT` tunnel to the server and port and, if successful, carrying on the conversation above
(including the TLS negotiation) over that tunnel; with no proxy, the submission connects to the
server directly. If the proxy is not available or does not open the tunnel, or if the daemon is
started with a configuration document it cannot use, the message is not sent. The result of the
attempt is reported; here, that the mail server could not be reached, or that no connection was
made.

The addresses and the subject are checked before they are written, and none may carry a line break,
so nothing a destination or an event supplies can add a header or a mail command. The body is
quoted-printable, every line ends in CR LF, and a line that begins with a dot is sent with a second
one in front of it.

What a server's answer means depends on when it came. Before the line that ends the message is
written, nothing was sent: a 4xx is a request for later, and a 5xx, a server with no STARTTLS or a
certificate that does not verify is an answer about the destination, so the attempt is abandoned
rather than marked uncertain. Once that line is written, a 2xx is delivered, a 5xx is a refusal, and
anything else, silence included, is an outcome nobody knows. A reply's own words are never written
down, only its code and its enhanced status code, because a server's words can repeat what it was
sent.

### Retries and uncertainty

Retry follows from the destination rather than from optimism. A destination that deduplicates by a
delivery identifier the host chooses is presented again after an unknown outcome. One that does not
is not: the record says the message may have arrived and may arrive twice if it is sent again, and a
person is told that rather than a guess. That is every Slack, Discord, Telegram and email
destination, and a webhook configured without an identifier.

## Privacy mode

Enabling privacy mode fences the delivery outbox at once. Nothing that carries content is offered to
a sender, and the fence is in the read every sender makes rather than in a flag each of them
remembers to check. Work that was admitted and never dispatched is taken back, and its bytes go with
it. The queued request bodies and the encrypted objects a preview's excess moved into are removed.
The records of what happened stay, because a host that forgot its own attempts could not tell a
person what the device did not see.

Cleanup is not complete while an attempt from before the fence is on the wire. An outcome nobody
knows is not waited for: under the fence nothing asks the gateway about a notification from before
it, so the wait would never end, and it is listed as a copy that may have left. A result produced
under an earlier generation is refused rather than published.

A pending question or approval still alerts a paired device while privacy mode is on, under the
grant the device holds, but with no preview and none of its words. A completed pairing does too, to
push destinations only and not to the device that paired. The notification is the generic
alert, grouped on the device by its rule and the privacy generation and by nothing that names the
session. It is the only thing the outbox takes under the fence, and it is admitted in the same
transaction as its event. Every other announcement decided while privacy mode is on is taken from
the store and settled with nothing produced, and it is never sent after privacy mode ends, because
turning privacy mode off cannot reconstruct what was withheld. The store stamps each decision with
the privacy generation it was made in and whether privacy mode was on in it, and a decision is
produced only under the generation in force, with privacy mode on or off, whatever either clock
says. One decided in an earlier generation, such as one quiet hours held across a private period, is
settled with nothing produced. So is a question or approval decided before privacy mode was turned
on and not yet taken, which gets no alert. A decision that quiet hours held over one not yet taken
shares that one's stamp, and each of the two is judged by it when the feed takes it. One decided
before the store stamped decisions has only the time it was decided at. With privacy mode off it is
dropped when that time is at or before the moment privacy mode was last turned off, and one with no
time at all is dropped once any end of privacy mode is on record. With privacy mode on, such a
question or approval still gets the generic alert, whatever its time. A journal brought forward from
an earlier build that had been through privacy mode records the time of that migration as the moment
privacy mode ended, because the earlier build did not record when.

The alerts are the only rows of the generation the fence stands at. Cleanup acts on rows of earlier
generations, so running it again at every start leaves them alone, and turning privacy mode off
takes back the ones nothing has sent. A question about an alert whose outcome nobody knows is asked
while privacy mode is on, because the alert belongs to the generation in force and carries nothing.
Once privacy mode is off that generation has ended, and the alert is not asked about again.

What has already left is not erased and is not claimed to be. Notifications a provider queued and
messages another service accepted are listed as retained artifacts, each carrying the notification
and destination it is a copy of so that a separately authorised deletion action can name exactly the
artifact a person chose. The `deletable` flag says whether this host holds a way to ask for a
removal. It is false for a message in another service and for what is on a device or in a mailbox.
It is true for a notification the push gateway took or may have taken and that this host will not
present again, while the destination is the one the notification was admitted for: the host can ask
the gateway to delete the record it still holds for it. The journal keeps only a digest of that
destination, so a registration with the same values, a change of previews and a rejected token (the
destination then keeps its credential, across a start too) leave the flag as it was, while a new
grant, stored-envelope key, installation or authorisation clears it, and a row recorded with no
digest never has it. Deleting reaches nothing a provider queued or a device holds, and the host
records nothing of it, so the notification stays listed. `docs/host/README.md` describes the
deletion call.

## Session text

A notice holds none of a session's text. When an announcement's words are a session's record, the
summary is empty, and the only summary a notice carries is the host's own words. A sender that
carried a session's text would read it when it sends, through the daemon's release, which allows one
transport write at a time and only while the text's lease and the privacy state hold. No sender here
meets that contract: each hands its bytes to a transport that sends them later on its own. So none
carries session text, and each carries instead the generic alert, the host's own words, or the
sentence that names a message's readers.

An external message does name what happened and where, in the host's own words. When the daemon
takes an announcement for delivery it writes, with the notice and before the source's cursor
moves, the lines the message will carry: one sentence per rule ("A question is waiting in session
...", "An approval is waiting in session ...", "A command failed in session ...") that names the
session by its identifier and dated by when the condition was first seen. A notice about an
automation pause adds the host's own summary of it, which names the workflow or the
causal chain by identifier and the limit or the refusal as the workflow journal records it (a limit
on a node's wait names the node by the identifier its author gave it); no other rule carries a
summary out. Nothing a session said is in the lines, and a worker's words cannot be: the attention
store keeps none. The lines are checked when the message is composed, against the grant of the rule
that sends it, as far as each is about a session: a line naming a session the grant does not reach
is left out and counted in the message, and a line dated before the history the grant reaches (for a
grant with no history bound, before the grant began, whether or not it includes the live screen) is
left out and the message says so without a number. For a destination whose history starts at a
moment the date is decided first. A line that names a session the grant does not reach, and is also
dated before its history or has no recorded date, is left out for its date and is not counted. A
notice about a session the grant does not reach produces no message for that destination at all. A
line that names no session is the host's own words about the host or an automation, and the grant's
right to be told of that is all it needs. A recovery that produces from the same event again
composes from the same input lines and applies the destination's current grant to them again.

A request already handed to a transport can still leave after a lease lapses or privacy mode turns
on, within that sender's own deadline. What it carries then is only the generic alert, the host's
own words, or the readers' sentence, never a session's text.

## Where the state lives

There is one delivery journal per environment, beside the daemon's other state, keyed by underlying
event, destination and attempt. A state transition, the attempt behind it and the outbox row that
follows from it are written in one transaction. Every notification an event produced, what they
spent from the destination's allowance, and the event's own completion are written in another.

Budgets, cursors, queued work and the collapse window survive a restart and a reboot. A store that
has lost a table or its privacy row is refused rather than reopened as an empty one, because an
empty outbox says the opposite of what is true.

A delivery credential is never written here. The journal holds the identifier of the authorisation,
which names it and proves nothing.
