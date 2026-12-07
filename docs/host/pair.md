# Pairing a device with `kr pair`

`kr pair` with no word after it pairs a device with this host in one run, at a terminal. The words
`kr pair invite`, `kr pair status`, `kr pair confirm` and `kr pair cancel` do each step alone, with
the same checks, and stay as they are.

## What one run does

1. It issues an invitation for an owner device, as `kr pair invite --owner` does, and shows it the
   same way: the code and a QR code, or only a QR code with `--direct`, which a device on this
   network scans. An invitation lasts five minutes.
2. It reads the host's status of the invitation until a device has answered it. The run waits for
   that device. To stop earlier, withdraw the invitation with `kr pair cancel <invitation>` from
   another terminal, which ends the run with code 10; an invitation that nobody withdraws ends
   after its five minutes.
3. It shows the verification value that the new device shows, and takes the answers that
   `kr pair confirm` takes, then approves the device.

On a host with no owner yet, the two answers are typed at the terminal itself: `pair` before the
invitation is issued, and the verification value before the device is approved. Both are read from
the controlling terminal, not from standard input. On a host that has an owner, an owner device
confirms each step, and the run waits for it, as the plain commands do.

A run that was ended from the keyboard leaves its invitation open until its five minutes pass. The
next run finds it, says so, and asks whether to end it and make a new one; it never leaves two
open, and it never approves an invitation that it did not issue itself. A run notes its invitation
in the host's runtime folder, which a host restart empties, as it ends every open invitation.

When an invitation ends without a pairing because its time ran out, the run says so and asks
whether to make a new one. A new invitation is issued only after the old one has ended: an
invitation the host still holds open past its time is withdrawn first. The old invitation's
identifier is never approved; a new invitation is approved by its own.

## Where it runs

The ceremony's checks are those of the plain commands, and are not repeated or relaxed here.
Standard input and output must be terminals, the controlling terminal must open, and the run must
be outside every KalaReach session. The first owner is confirmed only on those terms (see "A host's
first owner" in the command line's reference). With no terminal the run refuses and names the three
plain commands, which run one at a time.

The guided form has no `--json`. A script runs the plain commands, each with `--json`.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | A device was paired and approved |
| 2 | `--json` was given |
| 6 | No terminal, as for the plain commands |
| 8 | The run is inside a session, or the host refused a step, as for the plain commands |
| 10 | The pairing was cancelled: the invitation was withdrawn or the device was denied |
| 11 | The invitation ended and the person did not ask for a new one |

A program that starts `kr pair` as a child with all three streams inherited reads only its exit
status: 0 means a device is paired, and any other code means it is not.
