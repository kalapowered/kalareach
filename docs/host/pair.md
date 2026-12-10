# Pairing a device with `kr pair`

`kr pair` with no word after it pairs a device with this host in one run, at a terminal. The words
`kr pair invite`, `kr pair status`, `kr pair confirm` and `kr pair cancel` do each step alone, with
the same checks, and stay as they are.

## What one run does

1. It issues an invitation for an owner device, as `kr pair invite --owner` does, and shows it the
   same way: the code and a QR code, or only a QR code with `--direct`, which a device on this
   network scans. An invitation lasts five minutes. It does not print the commands that approve a
   device by hand: the run approves the device itself.
2. It reads the host's status of the invitation until a device has answered it. The run waits for
   that device. To stop earlier, withdraw the invitation with `kr pair cancel <invitation>` from
   another terminal, which ends the run with code 10; an invitation that nobody withdraws ends
   after its five minutes.
3. It names the device that answered, and takes the answers that `kr pair confirm` takes, then
   approves the device.

On a host with no owner yet, the run issues the invitation at once: it asks for no word, because
the person typed the command at this terminal just now. The QR picture is drawn first, and the
invitation's text ends with the sentence `This computer has no owner yet. The device that you
approve becomes its owner, with full control until you revoke it.` and then the code line, so that
a terminal of 24 rows shows both. The one answer typed at the terminal itself is the verification
value, before the device is approved. The run does not show the verification value: the person types the value
that the new device shows, so a value cannot be copied from the terminal. A value stays good for
two minutes. A value that does not
match, or that the host does not take while the device still waits (for example because its two
minutes ended while it was typed), is asked for again, three more times; after the fourth the run
ends the invitation, denies the device and says so. The value is read from the controlling
terminal, not from standard input. On a host that has an owner, an owner device confirms each step,
and the run waits for it, as the plain commands do.

The prompt for the value has no time limit of its own, and the run does not watch for a withdrawal
while it waits there: `kr pair cancel` ends the invitation at the host at once, and the run learns
of it when a line is typed, because the host then refuses the confirmation and the run reads how the
invitation stands. The host refuses a confirmation that comes after the invitation ended.

When a confirmation fails, or its answer is lost, or a withdrawal fails, the run asks the host once
how the invitation stands, on a new connection, and ends by that:

- a pairing the host committed ends with 0 and one line that says so;
- an invitation that was withdrawn or a device that was denied ends with 10, and no new invitation
  is offered;
- a device that still waits after a confirmation that was not taken is asked for its value again;
- an invitation that still stands after a withdrawal that failed ends with 1: the run says so and
  keeps its note, and no new invitation is issued until it has ended;
- an invitation that ran out of time, or ended for another reason, goes to the question whether to
  make a new invitation;
- when the host cannot say, the run ends with 1 and says that the device may be paired. It names
  `kr pair cancel <invitation>` and a new `kr pair`; it never sends the person to a command that
  shows the verification value.

A run that was ended from the keyboard leaves its invitation open until its five minutes pass. The
next run finds it by its note and reads how it stands. A device that the host paired with it in the
meantime is said, with its name, and the run ends with 0 without a new invitation. An invitation
that is still open is said, and the run asks whether to end it and make a new one; when the person
says no, the host is read again first: a pairing committed meanwhile ends with 0, an invitation
still open ends with 11, and the invitation stays open until its time ends. A run never leaves two
invitations open, and it never approves an invitation that it did not issue itself. A run notes its
invitation in the host's runtime folder, before it shows the invitation, and removes the note only
when it names its own invitation. The note stays when the host's answer about the invitation cannot
be had; where each later run then ends with 1, the words name the note's file, and removing it is
safe once `kr pair cancel` has run. The runtime folder is emptied by a host restart, which ends
every open invitation as well.

An invitation can be open with no note that names it: the run was interrupted while the invitation
was issued, the answer to the issue was lost, or the note could not be written and the withdrawal
failed too (the run then names the invitation and says so). The next run's issue is refused, with
code 8, because the host already offers an invitation. The words say that an earlier run may have
left it open, that it ends by itself within five minutes, and that `kr pair cancel <invitation>`
ends it now, for a person who has its identifier from that run.

The terminal is opened before the lock is taken and before the first invitation is issued, on a host
with an owner as on one without. No case opens it on a host with an owner where it cannot be opened.
The host is given 300 seconds to answer a withdrawal. That bound has no case of its own; the wrapper
that holds it has cases.

Only one guided run works in an environment at a time. A second run refuses before it asks
anything, names the invitation of the first run, and says that the pairing is finished there or
ended with `kr pair cancel <invitation>`.

When an invitation ends without a pairing because its time ran out, the run says so and asks
whether to make a new one. A new invitation is issued only after the old one has ended: an
invitation the host still holds open past its time is withdrawn first. The old invitation's
identifier is never approved; a new invitation is approved by its own.

A name that a device gave itself is shown with every format character (the direction marks and the
zero-width and invisible characters) and the line and paragraph separators written out as their
code points.

## Where it runs

The ceremony's checks are those of the plain commands, and are not repeated or relaxed here.
Standard input and output must be terminals, the controlling terminal must open before an
invitation is issued, and the run must be outside every KalaReach session. The first owner is
confirmed only on those terms (see "A host's first owner" in the command line's reference). With no
terminal the run refuses and names the three plain commands, which run one at a time. The plain
`kr pair status` shows the verification value that the host expects while a device waits. The value
to compare is the one that the new device shows, read from that device.

The guided form has no `--json`. A script runs the plain commands, each with `--json`.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | A device was paired: the host committed the pairing, whether this run or an earlier one issued the invitation. A line that could not be written afterwards does not change it |
| 1 | The run could not finish, and its words say which: the host could not say whether a device was paired (it may be), an invitation still stands after a withdrawal failed, an earlier invitation's state is not known, or a note failed |
| 2 | `--json` was given |
| 3 | The host did not answer in time, or the connection to it failed: nothing was confirmed by this call, the invitation stays open and noted, and the next run ends it |
| 6 | No terminal, as for the plain commands, or the terminal failed during the run (a device could not be shown, or a question could not be asked or its answer read): the device was not confirmed, the invitation may stay open and noted, and the next `kr pair` reads it |
| 8 | A refusal before a pairing: the run is inside a session, another guided run works here, the host already offers an invitation, the host refused a step, or the person typed a no, as for the plain commands |
| 10 | The pairing was cancelled: the invitation was withdrawn, or the device was denied, and nothing was paired |
| 11 | The person did not ask for a new invitation: the invitation ended, or an earlier run's invitation was left open or has ended |
| other | A failure that comes before the pairing and is the same for every command, such as a security library that cannot start or an update that holds the host (see the command line's reference) |

A program that starts `kr pair` as a child with all three streams inherited reads only its exit
status: 0 means a device is paired, 10 and 11 mean none is, and the other codes name a refusal
before a pairing (6, 8, 2), a terminal that failed during the run (6), a host that did not answer
(3), or an outcome that is not known (1).
