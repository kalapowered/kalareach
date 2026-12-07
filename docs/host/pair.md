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

On a host with no owner yet, the two answers are typed at the terminal itself: `pair` before the
invitation is issued, and the verification value before the device is approved. The run does not
show the verification value: the person types the value that the new device shows, so a value
cannot be copied from the terminal. A value that does not match is asked for again, three more
times; after the fourth wrong value the run denies the device and says so. Both answers are read
from the controlling terminal, not from standard input. On a host that has an owner, an owner
device confirms each step, and the run waits for it, as the plain commands do.

The prompt for the value has no time limit of its own. The host refuses a confirmation that comes
after the invitation ended, and the run then reads the host's answer once and ends as it says.

When a confirmation fails, or its answer is lost, or a withdrawal fails, the run asks the host once
how the invitation stands and ends by that: a pairing the host committed ends with 0 and one line
that says so; an invitation that was withdrawn or a device that was denied ends with 10; any other
end goes to the question whether to make a new invitation. When the host cannot say, the run ends
with 1 and says that the device may be paired: read `kr pair status <invitation>`.

A run that was ended from the keyboard leaves its invitation open until its five minutes pass. The
next run finds it, says so, and asks whether to end it and make a new one; it never leaves two
open, and it never approves an invitation that it did not issue itself. A run notes its invitation
in the host's runtime folder, before it shows the invitation, and removes the note only when it
names its own invitation. The note stays when the host's answer about the invitation cannot be had.
The runtime folder is emptied by a host restart, which ends every open invitation as well.

Only one guided run works in an environment at a time. A second run refuses before it asks
anything, names the invitation of the first run, and says that the pairing is finished there or
ended with `kr pair cancel <invitation>`.

When an invitation ends without a pairing because its time ran out, the run says so and asks
whether to make a new one. A new invitation is issued only after the old one has ended: an
invitation the host still holds open past its time is withdrawn first. The old invitation's
identifier is never approved; a new invitation is approved by its own.

## Where it runs

The ceremony's checks are those of the plain commands, and are not repeated or relaxed here.
Standard input and output must be terminals, the controlling terminal must open before an
invitation is issued, and the run must be outside every KalaReach session. The first owner is
confirmed only on those terms (see "A host's first owner" in the command line's reference). With no
terminal the run refuses and names the three plain commands, which run one at a time.

The guided form has no `--json`. A script runs the plain commands, each with `--json`.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | A device was paired: the host committed the pairing |
| 1 | The outcome is not known: the host could not say how the invitation stands, and the device may be paired |
| 2 | `--json` was given |
| 6 | No terminal, as for the plain commands |
| 8 | A refusal before a pairing: the run is inside a session, another guided run works here, the host refused a step, or the person typed a no, as for the plain commands |
| 10 | The pairing was cancelled: the invitation was withdrawn, or the device was denied, and nothing was paired |
| 11 | The invitation ended and the person did not ask for a new one |

A program that starts `kr pair` as a child with all three streams inherited reads only its exit
status: 0 means a device is paired, 10 and 11 mean none is, and the other codes name a refusal
before a pairing (6, 8, 2) or an outcome that is not known (1).
