# Desktops, logout and sleep, per platform

A session's terminal and its processes are different things. `kr new --invisible` decides whether
you see a window; the execution profile decides which desktop the commands inside the session can
reach. This page is the per-platform half of that: how each platform names a graphical login, what
it does to a session when that login ends, and what each one lets the host do about sleep.

## What identifies a desktop

Four things, together: the operating-system user, the platform's own login-session identifier, the
boot the host is running, and the login-session generation. Any of them changing is a different
desktop. The generation is there for a reason: Linux and Windows both reuse a login-session
number, so the number alone would say a session created in one login belongs to the next one to get
that number.

On macOS and Linux one process owns the login session, and its kernel start value is the
generation. That process is created with the login and dies with it, so two logins are told apart
even when the platform hands out the same session number. On Windows the logon process of a session
belongs to the system, and an account without administrative rights, or an administrator whose
token is not elevated, cannot open it. The generation is the time the system records for the
session's user to have logged on, which the account reads for its own session whatever its rights.
A later sign-in to the same session number logs on later. The system records the time of the most
recent connection apart from the logon time, so a reconnect to a disconnected session is not
meant to move the logon time; no run of this host has reconnected a session to show it, and a
reconnect that did move it would read as another login. This host does not establish that the
system gives a fresh logon time to every authenticated sign-in to a session, so where it did not,
the next sign-in would read as the same desktop. Telling those apart needs a per-user agent inside
the session itself, which this host does not install, so the Windows answer is weaker than the
other two and the tables below say where that shows. A Windows session bound under an earlier release recorded
the logon process's start value as its generation, which the logon time does not equal: it reads
as another login.

| | macOS | Linux | Windows |
| --- | --- | --- | --- |
| The login session | the Aqua security session behind the user's graphical launchd domain | the login manager's session for the user's graphical login | the interactive logon session |
| Read through | `launchctl print gui/<uid>`, whose handle is the security session and whose creator is the process below | `loginctl show-session`, for the session the login manager reports as the user's display | the system's record of the session the worker's own process runs in, which the account reads whatever its rights |
| The owning process | `loginwindow` | the session leader | none: the generation is the session's logon time |
| Also reported | whether the domain is the graphical one, and whether the screen is locked while this user is the one at the console, which is the session the window server's lock state is about | the session type (X11 or Wayland), its desktop environment, its state and its locked hint | whether the session is a remote desktop one, from the name of its window station |
| Not read | | | whether the session is attended, locked or disconnected, so its availability reads as unknown rather than as a screen that is there for the taking |

A reading that names a login session but not its generation is not a desktop. The platform session
number alone cannot tell one login from the next one given that number, so a context built on it
would say a session created in one login belongs to another. Such a reading is treated as this host
not having found out, which is a third answer and not the same as there being no desktop: a
desktop-bound session closes when the platform says its login has gone, and not when the platform
declines to answer.

A session records that identity when it is created, and `kr status` prints it. On macOS and Linux a
worker asks one question afterwards, on every wake of its supervision: is the process that owns my
login session still running, with the same start value? That is one kernel query, which is what
lets it be asked that often. On Windows no process answers, so the worker asks the system for the
session's record again, no more often than every 30 seconds, and a login that ended is noticed when
a query next answers after that.

A worker that is already gone cannot be asked, so the host reads the desktop the worker reported
from the registry's row of the worker, without opening the session's journal, and asks the platform
about that login session by its own identifier. Which desktop the host has now is a different
question: one user can hold several logins at once, and a worker that crashed while its own login
carried on is a crash rather than a logout.

## What logout does

`desktop_bound` promises persistence through losing every attachment and through the control daemon
restarting. It does not promise persistence through logout, and it never rebinds: when the login
session ends, the session closes with `desktop_lost` and you create a new one.

| Platform | `desktop_bound` | `headless_user` |
| --- | --- | --- |
| macOS | ends with the graphical login. The worker's job is bootstrapped into the user's graphical domain, and a logout tears that domain down | under launchd, started outside the graphical login, in this user's background domain, so it has no Aqua access to inherit. That domain outlives the graphical login; how long it lasts after the user's last session is the platform's own behaviour, which this host does not read, so it reports the lifetime as not established rather than guessing. Work that must outlive a logout with certainty needs a service in the system's own domain, which is a different execution context and an installation step this host does not take. The daemon selects its supervisor once, when it starts: launchd if it finds a graphical domain for the user then, otherwise a detached process (described after this table), including when the question went unanswered. A daemon that selected a detached process reports that, with the lifetime not established, and does not report launchd; the host chooses no domain for its headless sessions, as the paragraph after this table says |
| Linux | ends with the graphical login session | survives logout only while lingering is enabled for the user, which keeps the user's service manager running. It is off unless somebody enables it |
| Windows | ends with the sign-out of the interactive session | ends with the sign-out. A per-user task runs in the user's own session and stops with it; work that must outlive a sign-out needs a service under an account granted the right to log on as a service |

`kr doctor` and `environment.capabilities` report the answer for the host you are on rather than
the one this table says you probably have. The answer names the service mechanism it is about, and
a claim that a headless session survives logout also names what makes it survive. Both profiles are
reported, whichever one the host creates sessions with, and each answer is one of five values:
`ends_at_logout`, `survives_logout`, `available_by_choice`, `no_service_manager` or
`not_established`. The answer for the `desktop_bound` profile is always `ends_at_logout`. The answer
for the `headless_user` profile is `ends_at_logout` on Windows, `survives_logout` or
`available_by_choice` on Linux according to whether lingering is enabled, and `not_established` on
macOS; a daemon that fell back to a detached process answers `no_service_manager` on Linux and
`not_established` on macOS for that profile, as the next paragraph says.

A Unix daemon that found no per-user service manager when it started (on macOS, no graphical
domain) falls back to a detached process: a worker leads a session of its own, and the plugin
runtime a process group of its own, each reparented when the control daemon exits. A worker started
that way is in whatever login context the control daemon is in: the host chooses no domain for it,
and a headless session's environment drops the desktop's variables. So the host does not place a
headless session there in a background domain, as it does through launchd. The host removes no
access that the daemon's own login context gives, so where the daemon runs in a graphical login,
which a graphical-domain question that failed or went unanswered does not rule out, the session can
inherit that login's access, and this host does not claim otherwise.
`kr doctor` names the mechanism as a detached process and reports the headless profile as
`no_service_manager` on Linux and `not_established` on a Mac, with the statement that what a logout
does to such a process is the platform's own behaviour, which this host does not claim to know.

Windows has no fallback and needs none: every worker and the plugin runtime are created by the
starter of the environment's scheduled task, in the logon session of the user the task logs on as,
so none is a child of the control daemon or in a job the daemon runs in. A headless session there
is started on a desktop of its own, on the window station for that logon that the headless
sessions share, and inherits no access to the interactive desktop. That is not a boundary against a
process of the same account, which can still open the interactive desktop by name; its capability
records say so.

### The control daemon under the service start

When `kr host startup --set service` has chosen the service start, the control daemon is itself a
per-user job, and a logout does to it what it does to a session of the matching profile. On macOS
its job is loaded into your graphical domain on a host whose sessions are desktop-bound by default,
so it runs in that login, reaches what the login reaches, the login keychain among it, and ends with
it. On a host whose sessions are headless it is loaded into your background domain instead, which
outlives the graphical login, and how long after the last session is launchd's own behaviour, as
for a headless session. On Linux the user manager that started it runs while you have any session
and, with lingering enabled, from boot, and the daemon runs with it.

Either way the job starts only when a command asks for it, never at login, unless the boot choice
below is made on Linux. So after a reboot or a logout that ended it, nothing runs until the next
`kr new`, or, with the boot choice, until the user's service manager starts. A daemon that ends takes no session with
it: every worker is a job of its own. A daemon the standalone start ran is in whatever login context
the command that started it was in, and on Linux, started by a command of a session, it moves out
of that session's service into a scope of its own where the user's service manager answers.

### Starting the daemon at boot on Linux

`kr host startup --set service --boot` writes the same definition as `--set service` with one more
section, `[Install]` with `WantedBy=default.target`, and asks the user's service manager to enable
the unit. The unit's text has fixed words only, and the daemon is named by its stable path. The
unit is written only where no other account can change the program, a folder above it or the folder
the unit goes into, up to your home folder. A folder that your own group can write is refused too:
systems that give each user a group of their own and a umask of 002 make folders such as
`~/.local` writable by that group, and `kr` does not read the system's group tables to prove that a
group has you as its only member. The words name the folder and the command that fixes it,
`chmod g-w` and the folder. The choice is refused for root, before anything is
written, and where the host's first start recorded the system's keyring as its key store (a keyring
opens only while someone is signed in) or recorded nothing yet. The enable makes one link in
`default.target.wants` beside the unit, which `kr` records in its own file
(`controller-service-link.json`) only where the link is new and points at the unit's file. The
record of the service definition holds the unit's exact text, so `kr host startup --clear` finds
the install section there and takes the enable back first, by removing that one link while it still
is a link to the unit's file, and only while the unit file is still what `kr` wrote. It never runs
`systemctl disable`, which removes every link of the unit, also one that someone else added.
`kr host startup --set service` without `--boot` takes it back the same way before it writes the
plain unit. `kr host startup` asks the manager whether the unit is enabled, and flags a boot unit
whose keys record no longer names the owner-only directory (a later first start chose the keyring).
The unit starts when the user's service manager does: at boot where lingering is enabled, and
otherwise at your next login. A home folder that opens only at sign-in (an encrypted home, such as
fscrypt, eCryptfs or systemd-homed) holds the unit and the keys back until then. Nothing reloads
the manager or starts the unit when the folder opens, so do not rely on the boot choice there. The
unit ends the daemon alone when it stops or restarts (`KillMode=process`): a worker that stands in the unit's own control group, as the daemon's
fallback puts one where no manager answered its probe, keeps running. `kr` reads the drop-ins that
the manager names for the unit and refuses one that sets a command or the start type. It does not
look at `KillMode` or at an install section in a drop-in, so a drop-in file of your own beside the
unit can still change what a stop ends and what an enable links. The boot choice is for Linux alone: macOS starts the host at login through the
login item, and Windows refuses the choice.

A unit that an earlier release wrote, and that nobody has changed since, lacks the
`KillMode=process` line; this release still starts the daemon from it and writes nothing at a start.
When that daemon stops (a stop, a restart, an update or a crash), its sessions end with it, so
`kr host restart` refuses before it stops anything, and `kr doctor` and `kr host startup` say so.
`kr host startup --set service` writes this release's unit, and writes again any other unchanged
unit that this release would write differently.

### Who can change what the login item starts

`kr host login-item install` makes the same check as the units before it writes the launch agent
on macOS or the autostart entry on Linux. The control daemon that the item starts, every folder
above it up to the root, and the folder the item is written into, up to your home folder, must
belong to you or to the superuser and must not be writable by a group or by others. A link on the
way is followed and its target is held to the same rule. Where a place fails, the command names the
first one and writes nothing. The two systems differ in one place: on a Mac, a folder that only the
group `admin` (group 80) can write is accepted, as `/Applications` is, because a member of that
group can already act as the superuser. A folder that any account can write, that another group can
write or that belongs to another account is refused on both systems.

### Enabling persistence on Linux

Lingering is the user's own setting. Installing the host does not enable it, creating a session does
not enable it, and neither does the power setting below. `kr host linger --enable` turns it on for
your own user without `sudo`: it reads the setting first, does nothing where it is already on, runs
`loginctl enable-linger` for your user number, and records a change from off to on that it made in
the file `host-linger` in the state root, with the identity of the file the login manager made for
you (its device, file number and change time). Where the system refuses it changes nothing and
prints the command for an administrator; where the setting cannot be read it changes nothing and
says so. `kr host linger --disable` turns it off only while lingering is on and that file is still
the recorded one: where lingering was turned off and on again since, or is off, it removes the record
and changes nothing, and where the setting or the file cannot be read it changes nothing. It is
refused for root. `kr host startup --clear` leaves lingering on. `kr setup` asks about it after a
boot start that the manager says is enabled. To turn it on yourself:

```sh
loginctl enable-linger "$USER"
```

Then `kr doctor` reports `survives_logout` for the headless profile instead of
`available_by_choice`, the next time it is asked. That holds for a daemon that found the user's
service manager when it started. A daemon that started its workers as detached processes goes on
reporting `no_service_manager` after lingering is enabled, and enabling it moves no running worker
into the service manager: stop that daemon and start it again where the service manager answers.
A session created after that runs under the service manager, and one already running stays a
detached process. Turning lingering off again is `loginctl disable-linger "$USER"`, and a headless
session that the service manager runs then ends when the user's last login session ends.

## What a reboot does

A reboot ends the live executions of both profiles: a desktop-bound worker went with its login
session and a headless one went with the machine. Every session recorded in an earlier boot is
closed as the control daemon starts, before it tries to recover anything, and their records say the
host restarted rather than describing a worker that vanished.

The boot each environment last ran in is kept in a `boot` file in its own state directory, beside
the registry. That is the only place that survives what a reboot removes: on most hosts the runtime
directory is cleared with the boot it belonged to, taking the published descriptors with it, so a
daemon that compared descriptors would find nothing to compare after exactly the event it was
looking for.

Every start records the boot it runs in, whatever it left undone, so a start in a boot reads no
session that boot made as one of an earlier boot. A session whose worker the kernel says is running
is never closed as the host's restart. A session of an earlier boot that another recovery holds, or
whose stores could not be taken safely, is left as it is; the daemon remembers it for as long as it
runs and closes it as the host's restart when its dead worker is next found gone. A daemon that
starts again has forgotten the session and finds the worker gone like any other. But the worker's
own record of its processes names the boot it ran in, and a record of an earlier boot gives the same
closure: the host's restart, with nothing listed as surviving. Where that record cannot be used, the
closure gives the reason for a worker found gone (`worker_crash`, or `desktop_lost` for a
desktop-bound worker whose desktop has ended). That is so when the worker's endpoint could not be
removed (so its stores are not opened), when the worker recorded no processes, when its journal
cannot be read, and when the record names no boot or one this host cannot compare with its own.

## Containers and Windows Subsystem for Linux

A container and a WSL distribution each have their own process namespace and their own idea of a
display. Neither reaches the desktop of the machine hosting it, and KalaReach does not pretend
otherwise: a session created in one gets none of the desktop's variables, and every desktop
capability in its environment answers `incompatible` with that as the reason.

A container is recognised by the markers its own runtime writes: the file a Docker container
carries, the file a Podman container carries, and the control groups a container's first process is
placed in. A WSL distribution is recognised by its kernel release and its own variables, and it is
checked for first, because a distribution can carry a container's markers too.

## Sleep

The host does not change this machine's sleep policy unless you ask it to. `kr host power` shows
the setting and changes it:

```sh
kr host power                        # what the setting is, and what it is doing
kr host power --set mains_only       # keep this host awake for admitted work, on mains power
kr host power --set battery_too      # the same on battery, which is a separate choice
kr host power --set off              # the default
```

The setting is one section of the versioned per-user host configuration document, `config.json` in
the environment's own state directory, which `kr doctor` prints the path of. A document whose
version this build does not know is left alone and the host fails closed rather than guessing at
it, so an unknown document means the setting is off. Writing it installs no
service, obtains no privilege and changes nothing else about the machine.

```json
{
  "version": 3,
  "revision": 1,
  "preferences": { "sleep_inhibition": "mains_only" }
}
```

`docs/host/README.md` has the whole schema, the precedence between a request, a profile and the
document, and the ceilings that intersect rather than default.

With the setting on, an assertion is held while the host has verified foreground work or a request
it has accepted and not answered. Four things count, and the host reads each of them rather than
guessing: a create it has accepted and not finished, a closure that is still stopping processes and
draining their output, a session whose worker reports an agent at work, and a session waiting for a
decision to be answered. An idle shell is not work, however much output it has produced. The assertion is released when those end, and `kr status`, `kr doctor` and
`kr host power` all print what is held and why.

Work begins and ends without the host being told, so while the setting is on the host looks at the
question every fifteen seconds, as well as whenever a session is created or closed and whenever it
is asked. Every step of one review is bounded: two seconds to ask its sessions, two for the
platform's own power-source query, and two for the facility to let go of the assertion. Taking one
is bounded at two seconds as well, and while the setting is off nothing looks at anything.

One review is not one answer about every session, though. A review asks as many of its sessions as
it can inside its two seconds and starts the next one where it stopped, so a host with more sessions
than that allows counts the rest as they last answered and asks them in the following review. The
time an assertion can outlive the work it was taken for therefore grows with the number of sessions,
in steps of the review interval. A worker that stops answering keeps its last answer until the
kernel says its process has gone or its session leaves the host's list of workers.

Four things count and the host reads each of them rather than guessing. Two come from its own
bookkeeping: a create it has accepted and not finished, and a closure that is still stopping
processes and draining their output. The other two come from what a session's worker reports about
itself: an agent at work, and a decision waiting to be answered. A session whose worker reports
neither contributes neither.

| Platform | The facility | What it asks for |
| --- | --- | --- |
| macOS | a power-management assertion, through `caffeinate -i` | that the system does not sleep because nobody is using it. The display is not kept awake; that is the person's business |
| Linux | the login manager's own sleep inhibitor, through `systemd-inhibit --what=sleep:idle --mode=block` | the same, and the inhibitor refuses automatic sleep rather than merely asking to be told about it |
| Windows | an execution-state request, made by a command this host runs | the same, for the session that command runs in |

Each facility ties the assertion to the life of a process, and the host runs that process as a
child with a pipe on its input. Releasing it is closing the pipe, and a control daemon that dies
releases everything it held, because the pipe dies with the process. Two endings are less graceful
and both are bounded: a facility whose acquisition the platform did not confirm is stopped, and so
is one that has not exited two seconds after its input ended, because an assertion held by a
process that hung would be a machine that stopped sleeping for good.

The assertion asks the operating system not to sleep on its own. It does not stop somebody closing
the lid, an administrator forcing sleep, or a platform policy overriding the request. KalaReach
treats every one of those as a possible loss of reachability rather than as something to prevent:
the host can be suspended at any moment, and every deadline is measured on a clock that counts
suspended time. So waking up never brings an expired action window, lease or grant back.

The platform's own listing is the thing that settles whether sleep is actually inhibited. On macOS:

```sh
pmset -g assertions
```

The assertion KalaReach holds names the process it is held on behalf of, and `kr host power --json`
reports the same process, so the two can be compared.

That listing is also what the host itself waits for. An assertion is reported only once the
platform has confirmed this one: macOS and Linux both name the holding process in a listing, and
this host compares the process it started rather than the name it asked under, so another
environment's inhibitor never acknowledges this one. Windows publishes no such listing an ordinary
user can read, so the command holding the request reports that its call succeeded and that is what
the host believes. A facility that is merely running holds nothing, and `kr host power` says the
operating system did not confirm an assertion instead of claiming one.

## What may be done on a desktop

Selecting a desktop is not evidence that anything may be done on it. `environment.capabilities`
answers each capability separately, says what produced the answer, and says what makes it stale.

Nothing in this answer performs the operation a capability is, and nothing changes a screen, a
clipboard or an input queue; the disclosed checks below are asked for separately. A platform query settles the two capabilities whose only conditions are which
desktop this is and what is installed: the display server, and launching an application. For the
rest, a query can refuse a capability and cannot establish one, because the operation itself is the
check and no permission is granted by asking about it. So each record says which of those happened.

| Platform | Established | Refused, with the reason | Left as `not_tested` |
| --- | --- | --- | --- |
| macOS | the display server, and launching an application, which needs no privacy permission | a capability whose facility is not installed | a screen image, synthetic input and the accessibility tree. Each needs a permission granted per signed application, which this host cannot read. Where it holds no result of a check for the capability, the answer says so and that nothing establishes it either way; the disclosed checks can give a result for the screen image and the accessibility tree, and never for synthetic input |
| Linux, X11 | the display server and launching an application | a context in which the query finds no `DISPLAY`, or neither `XAUTHORITY` nor `HOME`, which cannot reach the X server at all (the query reads the control daemon's environment); a capability with no tool installed | a screen image, synthetic input and the accessibility tree (where `accerciser` or `dbus-send` is installed) where a tool is installed and this context holds the display. X11 grants the first two to any client that holds it, and this host holds no result of a check that opened it |
| Linux, Wayland | the display server and launching an application | a capability with no tool installed | a screen image and synthetic input, on every compositor. Where the compositor is one of `sway`, `river`, `hyprland`, `wayfire`, `labwc` or `niri` and the tool is one built against the protocols they implement, the answer says no per-use permission stands in the way and that this host holds no result of a check for it; where the pair is not one this host can qualify, it says the route is not established rather than blaming a permission. Where the tool goes through its own service and the input devices, the answer names that route and says that those devices need their own permission. The accessibility tree is left as `not_tested` where `accerciser` or `dbus-send` is installed and refused where neither is. The record names the tool and the report names the compositor, and a reason gives each only as its class and length |
| Windows | the display server, and launching an application in the interactive session | a capability whose facility is not installed | a screen image, synthetic input and the accessibility tree, which act on whatever is on the screen |

Each record that found a facility also names it: its path, the number of bytes read, and a digest
of its contents. A tool replaced at the same path is a different file here even when it kept the
path, the length and the timestamps. The file is read a block at a time, and the bound is on the
work rather than on the clock: at most sixty-four mebibytes and the block that crosses that line
are read, in blocks of sixty-four kibibytes, and how long that takes is the filesystem's business.
A file with more in it than that is not identified at all, and the capability it serves then says
that this host could not identify its facility rather than claiming anything about it. The digest
is for noticing a
change rather than for proving one: a capability record is evidence about what is feasible, never
authority, and nothing here signs it.

### The disclosed checks

Reading `environment.capabilities` doesn't trigger any check. Taking an image of the screen, or
starting an application, are effects and a read must not have them. If the caller wants those to
happen they call `environment.capabilities.check`, after the interface has shown what each check
does. Only the owner may call it, on the host's socket. It returns immediately with where the checks
stand, because a run can take about two minutes.

The checks run in a session's own worker. A platform files a screen image or the accessibility tree
under the signed program that asks, and the daemon is a different program from a worker, so the
daemon makes a connection to the newest session which has the profile the host uses to make sessions
with, with a worker which speaks this release's protocol. With no such session nothing starts, and
the answer says so. Only one run may happen at a time.

The worker will read the owner's nominated file in each context. The setup page nominates it through
the platform's own file dialog: the application keeps the chosen path, sends it with the next
request and no other, and tells the page only the file's name. `kr host desktop-checks --file`
nominates a file too, by a path the person types, and runs the checks from the command line. With no
file nominated, the read check reads nothing and says so. The worker takes an image of the screen
on macOS, X11 and Wayland compositors that have the screen-copy protocol, and reads the
accessibility tree and starts an application only on macOS, each only where the platform doesn't
refuse it. The platform refuses in a container, in contexts without a graphical
login, when the desktop is locked and when it has ended. The worker will never perform synthetic
input, that record is kept by the platform.

The worker's findings replace the platform's record of each capability in
`environment.capabilities`, except where the platform is refusing the capability. The read check has
no platform record, so its record is added. The findings are valid until the worker goes away (or is
replaced), a new login occurs (new desktop generation), the execution profile changes or a tool
the checks use is installed, removed or replaced. When any of those things happen the findings are
dropped and the state will report `stale`. On X11 and Wayland the image's tool is found by its name,
so a finding that none is installed stands until the next run of the checks, which finds a tool
installed since. The checks won't be run automatically again. One thing
they can't detect is a change in permission, so the user needs to request a check again if that
happens. A grant that macOS gives only to a process when it starts reaches the next session's
worker. A daemon restart also loses the findings.

The host keeps the answer to a request for 30 days, in `capability-answers.sqlite3` in the
environment's state directory. A repeat of the action is given that answer, after a restart too, and
starts no run.

The revision every record carries advances whenever any of this changes. It is kept in the
environment's state directory and written before it is handed out, so a host that restarts does not
hand out a revision it has used before; where that record cannot be read the revision stays at
zero, which claims nothing, rather than starting again from one.

The Wayland answers name the route as well as the tool, because the three routes a Wayland desktop
offers are different things: a protocol the compositor implements, the desktop portal (which asks
the user each time), and a tool's own service reaching the input devices directly. A permission
prompt cannot supply a protocol a compositor does not implement, so a tool built for one
compositor family on another leaves the answer unestablished rather than blamed on a permission.

A locked desktop refuses the screen and keeps the session: the capability says
`temporarily_unavailable` and the session and its processes are unaffected. A session bound to no
desktop (the headless profile, an SSH-only host, a host with no graphical login) gets no desktop
capability answered, and says that rather than reporting a permission problem. Where the platform
puts every one of a user's processes in that user's own interactive session, as Windows does, the
record says that nothing establishes that such a session cannot reach a desktop either: on Windows
a headless worker is started on a desktop of its own and inherits no access to the interactive one,
which does not stop a process of the same account from opening it by name.

There is no general desktop-control interface. Desktop automation here means your own tools running
in the selected context under the permissions the operating system actually granted them; the
`automation.manage` right is about workflow definitions, not about pointers and keyboards.
