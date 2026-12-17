# The managed shell packages

[README.md](README.md) is the contract. This is what the packages do to keep it: which lines of
each shell change, what the added sources are, how a package is built and identified, and under
which licence each part travels.

Three of the four are built from an upstream release the manifest pins by URL and SHA-256. Nothing
upstream is copied into this repository, except the twenty official patches of Bash 5.3, which GNU
publishes as separate files and no tarball includes, one fix to fish 4.9.3's install rules that
no release contains yet, and one fix to zsh 5.9.2's line editor that the zsh-workers list carries
and no release contains yet: the Bash and fish files are kept exactly as their project publishes
them, and the manifest pins their SHA-256; the zsh diff is kept exactly as the list carries it, in a
patch file with a header of this package's own, and the manifest does not pin it. What lives here
is the patch sets, the bridge sources the
patches bring with them, the guarded startup entry and the manifest that ties them together:

```
shells/zsh/                          shells/bash/              shells/fish/
  manifest.json                        manifest.json             manifest.json
  LICENSE            (Zsh licence)     LICENSE  (GPL-3.0+)       LICENSE  (GPL-2.0-only)
  patches/*.patch                      patches/*.patch           patches/*.patch
  src/*                                src/*                     src/*
  startup/kr-zshrc.zsh                 startup/kr-bashrc.bash    startup/kr-fish.fish
```

The fourth rebuilds no shell. PSReadLine is the editor the person already has, so what
`shells/psreadline/` holds is a module written for KalaReach and the marked profile block that
loads it:

```
shells/psreadline/
  manifest.json      (the range it was qualified against, rather than a release to fetch)
  LICENSE            (BSD 3-Clause, because nothing upstream is copied or patched)
  module/*
  startup/kr-profile.ps1
```

## Why a patched reader at all

A prompt hook cannot say whose keystrokes reached the line editor. In Zsh and Bash a key binding runs
after the reader has already decided what an empty-line Ctrl-D means: ZLE and Readline recognise that
end of file before an ordinary binding gets a look, so the decision has to be taken inside the
reader, at the instant the character is selected. The same is true of everything else the contract asks for: the
queues a fence rests on, the moment a line is accepted, and the ability to end a key wait without
throwing away what the person typed. None of it can be done from outside.

So the Zsh, Bash and Fish packages each change a small number of lines in their shell's reader and
add one bridge that speaks `kr-shell-bridge/2` over a Unix socket. The changes are published as
ordered patch files, which is what `scripts/build-shells.sh` applies and what continuous integration
verifies applies cleanly. The PSReadLine package changes no shell: its module speaks the first
protocol, `kr-shell-bridge/1`, wraps the editor's own entry points and puts its decision on the
gesture's key.

## What Zsh changes

There are seven patches, against `zsh-5.9.2`.

| Patch | Files | What it adds |
| --- | --- | --- |
| `0001-zle-reader-mailbox` | `Src/Zle/zle.mdd`, `Src/Zle/zle_main.c` | The mailbox and everything that hangs off it |
| `0002-zle-reader-state` | `Src/Zle/zle_misc.c` | Three reader states the detach condition needs |
| `0004-exec-command-resolve` | `Src/exec.c`, `Src/zsh.h`, `Src/Zle/zle_main.c` | The question in front of each command a line starts, and the launcher its answer can name |
| `0005-module-paths-from-executable` | `Src/init.c` | The default module path and function path, read from where the executable is |
| `0006-zle-host-replies` | `Src/Zle/{zle.mdd,zle_keymap.c,zle_main.c}` | A host's answer to a terminal query, taken out of the keys before the key lookup |
| `0007-emulate-option-scan` | `Src/options.c` | The scans of the option table that `emulate` and `emulate -l` run, with signals queued so that a trap runs after them |
| `0008-zle-registers-guard` | `Src/Zle/zle_params.c` | The editor's `registers` hash, left as the enclosing call made it when a trap runs inside a trap |

The first patch does five things, all inside `zle_main.c`:

- **`raw_getbyte` waits on the bridge as well as the terminal.** The reader already selects over
  the terminal and any watched descriptors; the bridge's descriptor joins that set, and the wait is
  entered whenever the bridge is connected rather than only when something else asked for it. This
  is the reader's own idle point, so a fence, a cancellation or a launch reaches the reader thread
  without a keystroke and without the reader blocking on anything but its input.
- **`zlecore` reads the mailbox at every key-sequence boundary.** One call, immediately after
  `getkeycmd` has resolved a complete sequence and before anything is executed, answers whatever is
  in the mailbox and then takes the end-of-file decision for the key that was just read. That call
  sits ahead of both of ZLE's end-of-file branches, so an eligible gesture never reaches either one
  and the person's `IGNORE_EOF` setting is neither read nor changed.
- **`zleread` reports the reader's boundaries.** They are the entry before `zlecore`, and the leave
  before acceptance returns, with the reason ZLE's own state gives: an accepted command, a
  cancellation or the root shell exiting. `zlecontext` says which reader it is, so a `PS2`
  continuation and `vared` are not the root editor's prompt.
- **`getbyte` records where each byte came from.** A byte from `kungetbuf` was pushed back by a
  widget or `zle -U`, not typed, and the detach condition excludes it for that reason.
- **The editor module loads the bridge when it is set up**, before the first primary reader, and
  gains one builtin, `kr-bridge`, which is how the guarded startup entry says its hooks are live.

The second patch sets three flags around the reads that ZLE keeps no state for: `quoted-insert`
waiting for its character, `universal-argument` accumulating digits, and an open bracketed paste.
An incremental search already has `isearch_active`, and a vi motion already has `virangeflag`, so
those two need no change.

Immediate acceptance is the mailbox's own: the reader installs the command, answers, sets `done` and
returns from the read loop at the boundary it is already standing on. Cancellation is ZLE's timeout
path: the pending read ends, the longest complete prefix is dropped and the edit buffer is
untouched. A cancellation that finds nothing in progress ends nothing: it discards nothing, the
reader stays in the wait it is in, and the sequence the person starts next is their own.

The boundary is also where a key the person has just typed is still theirs. `getkeycmd` has
resolved a complete sequence and nothing has run it yet, so the reader reports that sequence as
input it is holding, and a launch that arrives at that moment is refused with `queued_prior_input`
rather than installed over it.

The fourth patch is the command integration's one point in the executor. `execcmd_exec` asks,
immediately before it forks an external command, when the command is in no pipeline, is not a
background job, holds no filename pattern still to expand and has no assignments in front of it. The
part of a pipeline zsh runs itself, a group at its end for one, runs with `list_pipe` set, which is
how the question tells it apart. Zsh expands a pattern and applies those assignments only in the
child, where `PATH` or `ARGV0` would change what runs, so a command with either is not asked about.
The question is a pointer, `kr_resolve_hook`, that the editor module sets when it loads and clears
in its `finish_`, so the executor never calls into a module that is not there; the bridge answers
it, and refuses everything but a top-level command of the accepted line that the root shell starts
itself. When the answer names a launcher, the forked child's `execute` starts it in the command's
place with the backend's variables added, and a launcher that cannot be started leaves the child
running the command as it was typed.

The fifth patch in the series allows the tree to be moved. A release is kept in a directory of its
own beside its predecessors, so the shell needs to find its editor and modules in its own tree
rather than in the prefix the build named. The method used is for `setupvals` to find where the
executable is (by reading `/proc/self/exe` on Linux, by calling `_NSGetExecutablePath` on macOS) and
to take `<prefix>` from `<prefix>/bin/zsh`. If `<prefix>/lib/zsh/<version>` is a directory and is
not the build's module directory, it uses this as the `module_path`, and every default function
directory that was under the build's prefix is moved under this one. If the shell is not in a `bin`
directory the paths it was built with are kept, and user settings in startup files are applied
afterwards and win.

The sixth patch changes one function and makes one variable visible. `getkeybuf` is where ZLE takes
each byte of a key from the terminal, and it now takes it through `kr_zle_key_byte`, which reads
with `getbyte` as before and asks the bridge about every Escape it gets. The bridge looks at the bytes the terminal has already
delivered and takes all of them when they are a whole answer of the host's query broker, as the
Zsh and Bash section of [README.md](README.md) describes; otherwise it pushes them back with
`ungetbyte`, so `getbyte` hands them to the key lookup in the order they came, and it keeps a note
of how many of the pushed-back bytes are its own, so the reader reports them as the terminal's and
not as keys a widget pushed back. A read that waits for the rest of a key keeps the one limit ZLE
took from `KEYTIMEOUT` when the line began, which is why `keytimeout` is no longer private to
`zle_main.c`: the bridge reads the value ZLE itself uses, not the parameter, which a widget may have
changed since. A `read -k` inside a widget reaches the terminal through `getbyte` directly, and `vared` and
`select` are declined by the reader context, so a program that asked for its answer still gets it.

The seventh patch changes no reader. `installemulation` stores the array that `emulate` is filling and the
emulation in two file-scope variables, then scans the option table with them. Zsh runs the trap of a
signal from the signal handler, on whatever the shell was doing. A trap that arrives in the middle of the
scan and runs `emulate -L zsh -o name` enters `installemulation` again, and when that call returns the two
variables still name its array, which is gone. The scan it interrupted then writes the rest of its options
there and leaves them as they were in its own array. `emulate -l` keeps the array it prints in a third
variable and has the same fault when a trap runs `emulate -l` in the middle of its scan. The patch queues
signals for the length of each scan, so a trap runs after the scan has ended and its own `emulate` runs
whole.

The eighth patch changes no reader either. While the line editor is active, zsh makes the editor's
parameters again before every trap, and `makezleparams` stores into the `registers` hash that
`createspecialhash` returns. The commands of a trap that is set as a string run at the level of the
hook that started them, so a trap that runs inside those commands finds the hash that the enclosing
call made, `createspecialhash` returns nothing, and the store wrote through a null pointer. A trap that
is a function runs one level deeper and makes a hash of its own. The patch stores only when a hash was
made and leaves the enclosing call's hash as it is. It is the change that the zsh-workers list carries
as message 55173.

## What Bash changes

There are twenty-five patches, against `bash-5.3`, which bundles Readline 8.3: the twenty official
patches of the 5.3 series, `bash53-001` to `bash53-020`, applied first with `patch -p0` as GNU
publishes them, and five of the package's own.

| Patch | Files | What it adds |
| --- | --- | --- |
| `bash53-001` to `bash53-020` | `patches/upstream/` | The fixes the Bash project published for 5.3, unchanged |
| `0001-readline-reader-mailbox` | `lib/readline/{Makefile.in,input.c,macro.c,readline.c}` | The mailbox, the reader's private counts, the cancellation and the pre-EOF decision |
| `0002-readline-reader-state` | `lib/readline/{text.c,kill.c}` | Two reader states Readline keeps no flag for |
| `0003-bash-bridge-activation` | `Makefile.in`, `shell.c`, `builtins/Makefile.in` | Loading the bridge, the prompt context and the builtin |
| `0004-bash-command-resolve` | `execute_cmd.c` | The question in front of each command a line starts, and the launcher its answer can name |
| `0005-readline-host-replies` | `lib/readline/{Makefile.in,input.c,kill.c}` | A host's answer to a terminal query, taken out of the keys before the key lookup |

Readline's buffering is why the mailbox is where it is. The reader returns pending and macro input
without consulting the character callback at all, and `rl_gather_tyi` can call that callback while
it fills a buffer, before preceding characters have changed `rl_end`. Testing `rl_end` from a
callback therefore classifies typeahead wrongly. So:

- **`rl_getc` reads the mailbox at the top**, which is the one point at which Readline has taken
  everything it had buffered and is about to wait for the terminal, and its `select` watches the
  bridge's descriptor beside the terminal's. While `rl_gather_tyi` is filling a buffer a guard
  keeps the reader's idle report and mailbox read from running, since the characters it is taking
  are not yet ones the reader has acted on.
- **`rl_read_key` records the input source** in four of its branches: pending input, a macro, the
  reader's own buffer, and the terminal. The branch that calls the event hook records none and
  reads no mailbox, so the patch leaves it as it is: the Bash this package pins never sets an
  event hook, and no read reaches that branch.
- **A cancellation returns a negative key.** `KR_RL_CANCEL` is negative and distinct from `EOF` and
  `READERR`, so `_rl_dispatch_subseq`, `_rl_insert_next`, `rl_digit_loop` and `rl_vi_domove` each
  end their own operation through the path they already have for a negative key. In
  `_rl_dispatch_subseq` and `rl_digit_loop` that path runs `_rl_abort_internal`: the executing macro
  is popped, pending input is cleared and the argument is reset. `_rl_insert_next` returns to its
  caller, and `rl_vi_domove` returns an error that its caller answers with the bell. In all four
  `rl_line_buffer` is left exactly as it was. A cancellation that finds nothing in progress returns
  no key at all, so the reader stays in the read it is in.
- **`readline_internal_char` takes the end-of-file decision** immediately before Readline's own
  `c == EOF && rl_end` and empty-line branches, after the next character has been selected. It
  answers native or consume, replaces no binding, and a consume continues the same `readline` call.
- **`readline_internal` reports the reader's boundaries**, including the leave before acceptance
  returns.
- **`input.c` and `macro.c` gain one accessor each**, for the bytes the reader still holds in its
  own buffer and the bytes left in an executing macro. A fence rests on the reader's state, so
  those counts have to come from the reader rather than from the kernel's idea of what is readable.

Which reader is running is Bash's to say, not Readline's, so `kr_shell_prompt_context` asks the
shell: `get_current_prompt_level()` returns 2 for a continuation line, and `this_shell_builtin`
names `read` while the `read` builtin is the one reading. Asking rather than tracking means the
answer is right however a reader is left, including through a signal or a timeout. The bridge
itself loads in `shell.c` before `run_startup_files`, so a startup file finds it already there.

The patch leaves Bash's parser alone on purpose. Bash ships a generated `y.tab.c`, and touching
`parse.y` makes the build regenerate it, which needs a Bison newer than several supported hosts
carry. Calling the two functions Bash already exports costs nothing and keeps the build to a C
compiler.

The fourth patch is the command integration's one point in the executor. `execute_disk_command` asks
after `search_for_command` has found the file and before `make_child`, when the command is in no
pipeline and is not a background job. `execute_pipeline` marks the last part of a pipeline while it
runs that part in the shell itself under `lastpipe`, because that part has no pipe arguments of its
own. `kr_bash_resolve`, in the shell's own half of the bridge, refuses everything but a command of
the accepted line: never one a function, a sourced or startup file, an `eval`, a trap,
`PROMPT_COMMAND` or a subshell runs. When the answer names a launcher, the forked child starts it in
the command's place with the backend's variables added to the environment it would have had, and a
launcher that cannot be started leaves the child running the command as it was typed.

The fifth patch changes where Readline takes a key from the typeahead and the terminal, and how it
asks whether input is waiting. In `rl_read_key`, a byte that is an Escape is offered to the bridge,
which looks at the bytes already delivered, from the reader's own buffer and then the terminal's
queue, and takes all of them when they are a whole answer of the host's query broker. Otherwise it
gives them back to the front of the reader's buffer with `_rl_kr_unget_delivered_char`, in order.
The buffer holds 511 bytes and the longest run the bridge reads ahead is 480, so what it gives back
always fits. `_rl_input_available` takes an answer that is at the front of the terminal's bytes
before it reports input, and asks again for what is left of its time limit, measured on a clock that
does not go backwards, so a caller that checks first and then reads is never sent to wait for a key
that was an answer. `_rl_nchars_available` counts the bytes the reader holds with the terminal's,
and the bracketed paste prefix reader reads them, so a paste whose opening was read ahead is still
found whole in a search or a command name. `_rl_kr_buffered` also counts the full ring correctly.
The reader's buffer keeps, for each byte, whether Readline put it back after it collected a
bracketed paste, to read the text again key by key (`rl_vi_overstrike_bracketed_paste` and
`_rl_bracketed_read_key`). The Escape of such a byte is not offered to the bridge, and the run the
bridge follows ends before such a byte. A byte Readline gives back with `_rl_unget_char` takes its
mark from a record of the marks of the keys it took, as long as the typeahead and read newest first,
so the bytes of a paste that Readline gives back in a row after a key sequence fails stay marked
behind keys that were typed. The reader's own reads and gives-back are not in that record. A key
taken from marked text reports the paste as its source, so it is never the end-of-input gesture. A
`read -e` is declined by the prompt context.

## What fish changes

There are seven patches, against `fish-4.9.3`: one the fish project published, applied first with
`patch -p1` as GitHub serves it, and six of the package's own. This shell's reader is Rust, so the reader's own half
of the bridge is Rust beside it and the shell-independent core is the same C the other packages
compile, built into the shell by the build script that already compiles C for the shell's own
probes.

| Patch | Files | What it adds |
| --- | --- | --- |
| `cmake-code-signature` | `cmake/Install.cmake` | The fish project's commit `95dccbe55eef`, kept unchanged in `patches/upstream/`: the inline install commands use `install(CODE ...)`, which every CMake accepts, where 4.9.3 wrote `install(SCRIPT CODE ...)`, which CMake 4.5 refuses at configuration. It is dropped when the pinned release contains the commit |
| `0001-fish-reader-event-bridge` | `src/env/environment.rs`, `src/fd_readable_set.rs`, `src/input/input.rs`, `src/input/decode.rs`, `src/input/binding.rs`, `src/reader/input.rs`, `src/reader/mod.rs`, `src/reader/reader.rs` | The mailbox, the reader's boundaries, the named binding and the bridge's view of the reader |
| `0002-fish-reader-state` | `src/input/binding.rs` | The states the detach condition needs that this reader keeps no flag for |
| `0003-fish-bridge-activation` | `build.rs`, `src/bin/fish.rs`, `src/builtins/mod.rs`, `src/builtins/shared/misc.rs` | The core compiled in, the `kr-bridge` builtin, and the bridge loading before the startup files |
| `0004-fish-command-resolve` | `src/exec.rs`, `src/reader/reader.rs` | The line the root shell runs as a command block with its capability, and the question in front of each command of that line, with the launcher its answer can name |
| `0005-fish-host-answers` | `src/input/decode.rs` | A device control string the reader does not use, read to its terminator, and a report of the window no longer taken for a mouse report |
| `0006-fish-pcre2-fork` | `Cargo.toml`, `Cargo.lock` | The `pcre2` dependency and its two lock entries name the project's fork of `rust-pcre2` at the tag `0.2.9-utf32-pcre2-10.50`, which carries PCRE2 10.50 in place of 10.43. It is dropped when the pinned release takes a `rust-pcre2` that carries 10.50 |

The first patch does five things:

- **The reader waits on the bridge as well as the terminal.** `next_input_event` already selects
  over the input descriptor, the completion port and the universal-variable notifier; the bridge's
  descriptor joins that set. The terminal is checked first, because what the person typed is theirs
  and anything the worker asks for waits behind it.
- **The mailbox is read at every key-sequence boundary and before every wait.** One call after
  `binding_execute_matching_or_generic` has resolved a complete sequence and before its binding
  runs, and one immediately before the reader blocks, which is also where a reader with nothing
  left to read says so.
- **`kr-eof-decide` joins the reader's own command table**, so the gesture is a named binding with
  the actual reader context. This reader decides end of file in a binding, so the named binding is
  the decision and not a wrapper around one made elsewhere.
- **`readline` reports the reader's boundaries**: the entry after the prompt has been drawn and
  before the read loop, and the leave with the reason the reader's own state gives.
- **The bridge's view of the reader** is one small block of accessors: which reader is running, the
  command line, whether a search is active, the two buffer operations a launch needs, the terminal's
  own end-of-file character and printing one line above the prompt.

The second patch adds what the exclusions need and the reader does not already keep: how many
events a sequence has peeked and not resolved, an input function waiting for the target character
it takes as an argument, `get-key` waiting for the literal key it reports, and where the character
being judged came from. A key the person types while the reader waits for the terminal's answer to
its own question is marked when the reader sets it aside, so it still counts as the person's until
a binding takes it and hands it back.

This is patch #4. It adds the two points of the command integration in fish: the interactive loop,
which reports the line the person accepted, and `exec_external_command`, which asks before it forks
an external command of that line.

In the interactive loop, right before a line is going to be run (after checking for empty lines and
wiping the line if need be - a skipped line will not leave anything in the next prompt). This is
only done if this shell is registered as a root shell and if there is no currently running line. The
worker is informed about the line returned from the editor, the current directory and the revision
of the current directory. The shell waits at most one second for the answer, and the capability it
returns is exported to a global variable named `KR_DETACH_TOKEN`. When the last command in the line
ends, the block finishes with the status according to fish, and the variable is removed (note it
never touches the universal store) before the normal `fish_postexec`, title update and exit request
are run. Note that, as with the zsh and bash hooks, the `fish_preexec` and `fish_title` hooks and
the job and signal handling in the line will see this variable.

If a ctrl-c or other signal ending the shell arrives while informing the worker, the line ends
without running and the end block is returned with the status 128 + signal (e.g. 130 for ctrl-c) and
no `fish_preexec`, `fish_postexec` or OSC 133 mark is written for the line. Note that ctrl-c at the
prompt from a previous completion or binding is cleared before this so it will not skip a line. Also
note that readers started during a line (e.g. breakpoint or source -) are considered to be the
builtin 'read', will not make the prompt generation go up and will not own anything, so they will
run in the block of the outer line, with its capability, and a command typed at that prompt asks for
nothing and carries the outer token.

In exec_external_command, right before forking to run an external command. This is only done if the
command is run from a line (no function - and thus no alias - source, eval, command substitution,
event or prompt), on the main thread, with only one process in its job, in the foreground, with no
variable assignments before it and with no pipes or other buffers in its IO. Also, the block stack
must only contain (if|while|for|switch|begin) blocks from the line and the top block. (Note that
"begin; cmd; end &" is in the foreground in fish, only "cmd & " is in the background). The answer is
a launcher vector and the shell's own environment with the variables from the answer added, both
built before the fork, so that nothing allocates after it. The child starts the launcher with
execve. If the launcher fails to start, the command as typed is run instead. A launch takes the
forking path and not posix_spawn, because the child is where the launcher starts. If ctrl-c or
another signal to end the shell comes in while waiting for an answer, the command is not started and
the above status codes are returned.

The fifth patch fixes two places where the reader's parser did not read a terminal's answer to its
end. The reader decodes the strings and reports a terminal sends in answer to a query and keeps the
ones it uses: the terminal's version, a capability, a colour and the cursor position.

- **A device control string it does not use.** The reader gave up on any other such string after the
  first byte or two, which left the rest in the input to be typed into the line: the terminal's
  tertiary device attributes (`ESC P ! | id ST`) and its report of a setting (`ESC P 1 $ r setting
  ST`) are two that the host's query broker writes. The reader now reads these two to their
  terminator once the header says which they are, as it reads the strings it uses. A byte that does
  not come within the reader's own wait for the next byte of a sequence ends the string early, as it
  ends any other. Inside a bracketed paste the strings are not read to their end, because a terminal
  never answers there and a string would take the end of the paste. When the header is `ESC P !`,
  `ESC P 1 $` or `ESC P 0 $` and the byte behind it does not continue the string, the string is left
  as it was, and the byte read to tell is read again from the start, as the first byte of a key or
  of a sequence of its own: text typed behind an Alt-Shift-p and `!` or `1$` is not taken for the
  string, and a cursor key or the end of a bracketed paste behind the header is the sequence it is.
  A string with any other header is left as it was, and the one byte that told it is lost, as
  before.
- **A report of the window.** Any control sequence ending in `t` was taken for the old
  mouse-highlight report, which takes the next two bytes with it, so the two keys a person typed
  behind a report of the window (`CSI 8 ; rows ; columns t`) were lost. That mouse report has no
  parameters, so a sequence that has some is no longer taken for one.

The other readers need a hook of their own, because they take the bytes of an answer as keys; this
one decodes the answer, so its parser is where the answer was dropped or left.

The guarded entry is a file of its own under `conf.d`. Files there run before the person's
`config.fish`, so the entry registers a one-shot handler on the first prompt: by then the person's
configuration and key bindings are in place, and the integration goes on top of them.

## What the PSReadLine package qualifies

Nothing is patched and nothing is rebuilt. The module wraps the host's own `PSConsoleHostReadLine`
for the reader's boundaries, wraps the editor's own operations so the reader has a boundary to answer
at and the states they wait in are observable, and puts its end-of-file decision on the configured
gesture in front of whatever was bound there. In the Vi edit mode the wrapping of the editor's
operations and the decision are in the insert table only, as the contract's
[PSReadLine](README.md#psreadline) section says. It calls the editor's published API and reads the
editor's own key queue, which is what a fence rests on and what the editor publishes no count of. It
also writes to that queue, to queue the key it starts a read with and to give back a key that a
host's answer did not hold, and it binds the three chords that begin a host's answer and the start
key.

The editor's own queue is read live and refused when it cannot be: the two fields exist, the editor has an instance, the instance has a queue and the queue answers with a count. A build that renames the queue, has none, or holds something that is not a queue is refused as `psreadline_queue_unreadable` when the module loads, and again when the hooks activate after the profile, because a profile that runs in between can import another editor. The module also calls the editor's own read of the next key, to take a host's answer to a terminal query out of the keys before any of it reaches the line, and an editor that keeps none the module can call is refused as `psreadline_key_read_unreadable` in the same two places. An editor whose queue stops answering later reports its queues as not drained rather than empty. Outside Windows the module also reads the input the .NET runtime has taken from the terminal and not handed to the editor, in its buffer, in the keys it has made and in the bytes its decoder holds for a character not yet whole, and asks the runtime's own poll whether the terminal's queue holds anything. A runtime that keeps no reader where the module was qualified to find it is refused as `runtime_reader_unreadable`, at the two points the editor's queue is checked; the decoder it reads is a field of .NET 9 and later, so the .NET 8 of PowerShell 7.4 is such a runtime; one whose reader stops answering later reports its queues as not drained.

The module goes in front of the host's read-line entry point when it loads, before the person's profiles run. A check that ends the last profile asks whether the host would still call the module's own function or the editor's own function, by identity and by the text the editor's own file gives the function, compared character for character, and not by module name. An editor whose file does not define the function once is refused as `psreadline_reader_unreadable`. Any other command under that name is refused as `reader_replaced`, and the session being created closes with that loss. The commands refused are a function that replaces the entry point, one that wraps the one before it, one that calls the editor directly, one made inside the editor's module scope, an alias, and the editor's own function replaced where it lives and exported again. The editor imported again puts its own function back, and the module goes back in front of it.

Two behaviours follow from wrapping the editor's functions. Outside the detach condition the gesture's key runs what was bound to it before the module's decision went there: the person's own script, which runs as the person wrote it, or the editor's own operation, which at an empty prompt ends the shell when it is one that exits, as the editor's own would. Where nothing was bound the key does what the editor does with an unbound key: the character the press carries goes into the line, and a press that carries none does nothing. PSReadLine's Windows edit mode binds no end-of-file chord, so there the gesture's key does this. The key that promotes a disabled or a changed gesture runs what stood on it before the module's decision went there, like every other press of it (see [PSReadLine](README.md#psreadline) in the contract). When a wrapped handler runs, the exit the editor signals is recognised through the exception chain and carried out by replacing the empty line with `exit` and accepting it, so the word `exit` is drawn and enters the person's history. The module also binds only a chord that the editor stores under the spelling it was given. The editor keeps `Ctrl+Alt+?` under the plain question mark, which is the key a terminal sends for it, so binding that chord would take over the plain question mark and whatever the person had there would go. The module leaves such a chord alone, and a configured gesture whose chord is one is refused as `gesture_chord_unbindable`. An editor that does not say how it spells a chord is refused as `psreadline_key_spelling_unreadable` when the hooks activate, because no chord could then be bound safely.

This module is the part that communicates with KalaReach's worker. Its main purpose is reporting to the worker the lines of text that it sees through its read-line wrapper, and relaying information about them. To this end, the first thing it does every time the user accepts a line by pressing Enter is report to the worker the text returned by `ReadLine`, which is the accepted line. The end of that line is the next entry to the wrapper, which reads the value of the automatic variable `$?` before anything else. On accepting the line, after telling the worker the line's text (the whole text, in case it's multi-line) and the directory in which native commands are to be started (that of the current `FileSystem` location's provider), the module tells the worker the revision of its working directory and awaits its answer for at most a second, and sets `$env:KR_DETACH_TOKEN` to the token the answer carries. In any case, when the wrapper is next entered, the module reports to the worker the end of the block it was processing and removes the variable from the environment, whether the worker answered or not. The variable is also removed by `Remove-KalaReachHooks`. Its removal is done by setting it to the `null` value of a string, which leaves no empty variable behind on Unix systems and adds no entry to the automatic variable `$Error`. Failure to send the data is traced but ignored, so that the module never takes away the user's PSReadLine.

After reading the status (using the method `GetValue` of the type `PSVariable` so as to not create an entry in the variable `$Error`), the module, for a line that `Resolve-KalaReachCommand` was called for, reports the value of the variable `$LASTEXITCODE` if it's an integer, or, for every other line and for that one when it isn't, `0` if the value of the variable `$?` is true, or if it's false, `$LASTEXITCODE` if it's a non-zero integer and the value of `$global:Error[0]` is the same as it was when the line was accepted or it's a native-command failure with that exit code, or `1` otherwise. Some cases are known in which the wrong exit code is read. These cases are (1) when Ctrl-C is pressed while the module is waiting for an answer to a line resolution, because in that case the pipeline is stopped before the native command is run and a stale exit code from a previous native command is read; (2) when, after a native command has failed, a statement that is not a native command fails without adding an entry to `$Error` and reads the stale code; and (3) when, in a line, a native command fails after an earlier error. The time it takes to run the function `prompt` is counted in the duration, because it's run between a command and the next entry; the function also inherits the token, and if it changes the value of `$LASTEXITCODE` or `$Error[0]`, the line's exit code is changed. The module does not wrap `prompt`. Ctrl-C pressed while the module is waiting for an answer to a line's acceptance is not taken: the line is run, and its block finishes with the line's own status. This behaviour differs from that of fish, in which a line for which an answer is awaited and that is skipped by pressing Ctrl-C exits with exit code `130`.

Prompts opened by a running line, either by calling the method `EnterNestedPrompt()` of `$Host` or by entering the debugger, are not lines. They report themselves as a reader of the `read` builtin, do not advance prompt generation, do not start nor end blocks, and do not wait for answers. Their acceptances do not carry context, so that the worker, which will still be expecting the outer line because the context of the reader it registered was `read_builtin`, will not replace it. The outer line's token, the text it accepted, and its resolve flag will remain the same.

This module installs a handler of its own for the commands PowerShell has found (`PostCommandLookupAction`) when its hooks go live, in front of the one the person set, which it calls first and puts back when the module goes only if its own is still installed; the person's handler for a name about to be looked up (`PreCommandLookupAction`) is not touched. A handler the person sets after that is theirs and stays where they put it: if it calls the one it replaced, this module's still answers once, and if it does not, the commands run as typed and the trace says the handler was replaced. When the module's hooks go while such a handler still holds the engine, the module's handler goes on calling the one that stood in front of it and does nothing else, so the person's chain is as it was before the hooks went in. The person's handler is asked once about each command, by the lookup that runs it, whether the shell runs it as typed or through the launcher, and what it makes of the command is what the module goes by: a handler that replaces the program with a function or a script block takes the command out of the integration, and one that throws leaves the command to run as typed. A program that the person's handler for a name about to be looked up answers with is a program found, and the integration treats it as one. The handler acts on a line that is one native command whose words are all constant strings the shell passes on as written (a variable, an expansion, a list, a pattern or a number that is not plain digits makes the line run as typed), and only when the command PowerShell found, once the person's handler has had its say, is an application: an alias, a function, a cmdlet or a script of the same name wins as it always did, and nothing is asked. It changes the lookup only when the worker answers with a backend, so a command the worker does not integrate keeps `$?`, `$LASTEXITCODE` and `$Error` exactly. The block it substitutes starts the launcher with the answer's environment on that one child, runs the program as typed once if the launcher could not be started, and lets a launcher that ran and failed fail once, so a profile that turns a failed program into an error cannot make the program run twice. After a command that ran through the launcher and ended as a command does, its exit code is in `$LASTEXITCODE` and in the line's block, and `$?` is true; where the person's profile turns a failed program into an error, that error is raised from the launcher, which it names, and `$?` is false. The module also exports two functions that a command lookup handler can use. The first is `Test-KalaReachCommand -Origin -Name`, which takes no executable, so a handler can substitute a script block only for a command the module may ask about (a substituted block changes `$?` and pipes text where the native command pipes bytes); and the second is `Resolve-KalaReachCommand -Origin -Name -Arguments -Executable`, which asks. Both functions answer the query only if the query's origin is `Runspace`, the runspace (or, more precisely, the session) is registered, a line is running in the session, a nested prompt is not open, the module is not owing an answer, the command name does not contain any of the characters `/`, `\` or `:`, the accepted line, when parsed, consists of one statement only, that statement is a pipeline, that pipeline has one element, that element is a command, no command is found anywhere else in the syntax tree, the command is not to be run in the background, the command has no redirections, the command has no `--%` (because, as of 7.4, the byte stream is lost with it), the command's first word is a constant string equal to the name ignoring case, and, for `Resolve-KalaReachCommand` alone, the executable is an absolute path, the executable's extension is either `.exe` or `.com` on Windows (other extensions are not integrated by the route), the arguments are a vector of strings, the call is not already in progress for the accepted line, and no earlier ask was sent for the accepted line. If all these conditions are met, a message of type `command_resolve` is sent and an answer is waited for at most one second, the time for the sending and the waiting being taken from the same time budget. A write to a named pipe is synchronous, as for every event the module sends, so that bound holds for the wait and not for a stalled pipe write. If the command is to be run as-is, the function returns `$null`; otherwise, it returns an object with the path to the launcher, the arguments to give it, and the environment variables to set in addition to the existing ones. The arguments to the launcher are the string `launch`, the string `--`, the path to the executable, and the vector of arguments sent by the worker, which should start with the name as entered. Any kind of failure, refusal, bypassing, or deadline exceeding results in the function returning `$null`. No arguments or values are traced. A command lookup function should pass to the function the origin and the name with which it was called, and the executable with which PowerShell looked it up. It should not create an entry in the variable `$Error`, and if it can't start the launcher, it should run the command as entered. Because the command lookup function is called before the first statement of the wrapper and any script it runs will replace the value of the variable `$?`, the function reads that variable first, and sets its value back last.

This module reads frames from the worker at key moments. On Unix, the worker's own suite starts this package under a real worker session and runs a startup prompt through it, as it does for the other three packages. The rest of the module is tested against the endpoint that the harness provides, and on Windows, through a named pipe.

`Publish-KalaReachQualification` is what `scripts/build-shells.sh` is for the others: it checks the
editor against the range the manifest pins, records what it found, installs the module and the
marked profile block under the same cache layout, and writes the identity record beside them. The
identity is a digest of the module, the manifest, the startup entry and the versions it qualified
against, so a changed module is a different package.

What that record qualifies is one editor, not a version range: two installations can both be inside
the supported range with only one of them qualified, so the module binds into an editor at the
directory the record names, at the version it names, and diagnoses any other by name. Which editor
a path names is the filesystem's answer rather than the path's spelling. The device and the inode
it reports name one directory whatever path led to it, so an editor reached through a link, or
through a parent directory reached another way, is the editor that was qualified; two directories
whose names differ only in case stay two editors wherever the filesystem keeps both. An editor
loaded from another directory, or at another version, is refused with the directory it was
qualified at and the one it is at now. The record holds that directory and that version and no
digest of the editor itself, so a different installation put at the recorded directory under the
recorded version is not something the record can tell apart.

The rule is that a package's own files are inside it, and that a package that builds no shell names
the host it qualified. This package installs no program: the host and the editor are the person's
and live wherever they installed them, and the record names the host as `shell.executable`, by an
absolute path to a `pwsh`, which a session starts directly. That keeps the shell the worker started
the shell the bridge speaks from, and leaves the person's PowerShell updates to the person. The
record's `launch` block adds what that host needs to its environment when it is started (the
runtime's location and the package's module directory first on `PSModulePath`); the module and
the startup entry stay inside the package, so a package that is moved starts its own. A session
reads the package of the account it runs as, as it reads that account's profile: an elevated session
reads the elevated account's package.

A host or an editor that changed after the publish is not the one the package qualified. A new
PowerShell version is refused at the handshake, and a new PSReadLine is declined by the module
before any handshake, so the create waits out its bound; both answers name
`Publish-KalaReachQualification`, which qualifies what the person has now. A Microsoft Store build of
PowerShell cannot be published for: its programs sit under `WindowsApps` and are not started by their
path, so the publish says so and the session can use `--shell-mode native_compat`.

[README.md](README.md) states what this mechanism can and cannot establish. The short of it is that
the reader is reached when it steps: the module's queue is serviced on the reader's own thread, and
a request that arrives while the reader is parked in its key wait is answered at the next point where the
module reads its mailbox.

## What the packages add

Each package adds the same shell-independent bridge to its shell's source tree, plus a small
adapter for that reader:

| File | What it holds |
| --- | --- |
| `kr_bridge.c`, `kr_bridge.h` | The endpoint, the frames, the handshake, the fence view, the pre-EOF decision and the reader's launch check |
| `kr_bridge_cbor.c`, `kr_bridge_cbor.h` | KR-CBOR-1: canonical encoding with map keys checked into order as they are written, and a bounded decoder |
| `kr_bridge_crypto.c`, `kr_bridge_crypto.h` | SHA-256, HMAC-SHA-256, base64url and a wipe the compiler keeps, for the one proof taken at startup |
| `kr_bridge_reply.c`, `kr_bridge_reply.h` (Zsh and Bash) | The shapes of the answers the host's query broker writes to a terminal, and nothing else: given the bytes of a run that starts with an Escape, it says whether they are not an answer, the start of one, or one |
| `kr_bridge_zle.c` / `kr_bridge_rl.c` | The reader's own state, read in one operation at one instant, and the shell's own string representation |
| `kr_bridge_fish.rs` (fish only) | The reader's own state and the shell's own variables and executor, in Rust beside the reader: the same reads, the line's block and capability, and the question in front of each command |
| `kr_bridge_bash.c` (Bash only) | What only the shell itself can do: put a variable in its exported environment or take one out, say which prompt it is at and what the last line exited with, and decide whether a command is one of the line's own |

The first three files are the same source in the three packages that compile them, and a test in
`crates/kr-shell-integration/tests/` asserts they have not drifted. They are duplicated because
each patch set has to be publishable on its own, against its own upstream project, under that
project's licence.

The core also notes that the worker doesn't have a fence for a reader (either because the previous
exchange ended with no fence, or because the published fence has gone), and the adapters will then
report to the worker that the reader is idle again, once the reader's own queues are clear. However,
the worker retries only when the reader next reports that it is idle, and it drops an idle report
that arrives while an exchange is still open, so the reader would not be fenced at that prompt. In
particular, if the reader reports that it is idle only once per wait, it stays unfenced at a prompt
of a shell that asks the terminal questions of its own. This is because the terminal's answers to
those questions arrive at the reader while the exchange for the prompt is still open, and that
exchange ends withheld.

Nothing in the bridge links against the rest of the host. It speaks to the worker over a socket,
and the reader calls into it through a small set of functions.

There are two things the adapters do that are easy to get wrong. An argument vector is quoted a word
at a time, *including the first*, and with the enclosing single quotes: a bare word at command
position would be a reserved word, an assignment or an alias rather than the name the caller asked
to run, and an unquoted `$(...)` would run. Zsh's own `quotestring` escapes for the inside of single
quotes and leaves the quotes to its caller, which is a trap. And on Zsh the text goes in through the
editor's own string representation: `setline` unmetafies what it is handed, so raw bytes above 0x7f
would change on the way in.

Quoting the first word does not decide what runs. If the first word of the vector is quoted, it is
still looked up as a command, and in Zsh, Bash and Fish a function or a builtin with the same name
runs instead of the program. In PowerShell the module keeps the name as given when nothing can stand
in for it, so that the lookup route still sees the launch, and it uses the full path of the
application only when an alias, a function or a cmdlet has that name. If no application with that
name can be found, the module refuses the launch with `buffer_not_empty`, the reason it gives for
any vector it cannot build a line from. If an argument is exactly `--%`, the module writes it as
`@('--%')`. This is the stop-parsing token in PowerShell, which the shell otherwise leaves out of
the program's arguments, wherever it appears.

On Windows, if target executable is a `.cmd` or `.bat` file, it will be run using `cmd.exe` which
reads arguments again for the second time. With the default or `Legacy` setting for native
arguments, PowerShell drops an empty word, leaves a double quote unescaped, and quotes a word only
when it holds white space, so some words may be modified or will be treated as commands when they
reach the batch file. The module does not build a command line for an argument vector that contains
such a word, and it refuses the launch with `buffer_not_empty` before anything runs, whatever the
setting for native arguments is. Specifically, the module refuses the launch if any word after the
program is empty, contains a control character or one of `"`, `%`, `!`, `^`, `&`, `|`, `<`, `>`, `(`
or `)`, or contains white space character(s) and ends with a backslash (as PowerShell will double
the backslash); or if the path to the program contains `%` or `!` (as `cmd.exe` will try to expand
them). For any other argument vector, the module will build the command line in the same way as it
does for any other program.

The characters `=`, `,` and `;` are safe to pass. They do not cause any injection and they will be
kept regardless of where they appear in a word when passed through `%*` (which is how package
manager's shims pass arguments). However, when such word has no white space and is retrieved by `%1`
to `%9` in a batch file, it will be split by these characters, which is consistent with how any
other arguments are handled. Note that PowerShell scripts are not batch files. PowerShell binds
arguments by itself, and the module does not reject any of them.

Losing the bridge does not turn a managed root shell back into an ordinary one. The handshake
leaves a mark that is never cleared, so a shell whose worker has gone holds no fence, consumes an
eligible gesture with the hint, and does not end itself on an empty-prompt Ctrl-D, wherever the
terminal has an end-of-file character, except in the PowerShell module's Vi command table, where
Ctrl+d is the editor's own. The PowerShell module on Windows has no such character: once its report
that the gesture is disabled has taken effect, its decision is off Ctrl+d and the key runs what it
held before the decision went there, which in the Emacs edit mode and the Vi insert table is the
module's own wrapper of the editor's operation, as the contract's PSReadLine section describes.

## The guarded startup entry

The entry is one marked block. Everything between the two marker lines belongs to the integration,
and removing the integration removes exactly that block and nothing else:

```
# >>> kalareach shell integration >>>
...
# <<< kalareach shell integration <<<
```

It goes at the end of `$ZDOTDIR/.zshrc` for Zsh, and at the end of `.bashrc` for Bash (or, for a
login shell whose first-read login file does not source `.bashrc`, at the end of that file). The
installation never replaces either file, never uses an alternate `ZDOTDIR` or a substituted
`--rcfile`, and never disables an existing profile.

The block is guarded by `builtin kr-bridge status`, which fails in any shell that does not have the
packaged builtin and in any shell that did not register a root integration. That covers every
child of a managed root shell, because the two bootstrap variables leave the exported environment
as soon as the handshake succeeds and a child therefore has nothing to attempt.

What the entry does is report that the user's own configuration has run and the integration's
hooks are live, which is what moves a session from authenticated to qualified. Zsh does it through
a one-shot `precmd` that takes itself out of `precmd_functions` and leaves the rest of the list
alone. Bash does it in the block itself, which is why the block belongs at the end of the file.

## The identity, and rebuilding it

`scripts/place-shell-sources.sh` puts each pinned source where the build looks for it. An archive comes from the manifest's URL or, if that server doesn't respond, a mirror. For fish, each crate that its build would otherwise download comes from static.crates.io, by the name and version in the lock inside the archive, and each git repository comes from its forge as a bundle, with a second copy on github.com for `fluent-ftl-tools`. The build fetches any sources that are missing and checks every digest. A fish build then compiles with cargo offline, using a dedicated cargo home, against those checked files.

`scripts/build-shells.sh` fetches the pinned tarball, verifies its digest, applies the patches with
no fuzz at all, copies the bridge sources in, runs the bridge's SHA-256 and HMAC-SHA-256 against
published answers, configures, compiles, runs the shell's own test suite and installs the result:

```bash
scripts/place-shell-sources.sh --all     # the pinned sources, first
scripts/build-shells.sh --all            # every package it builds
scripts/build-shells.sh --fish           # one
scripts/build-shells.sh --all --check-patches          # apply the patches and stop
```

fish is built through CMake rather than autotools, because that is what its own release ships with;
the manifest says which, and the Rust toolchain and the environment the build pins join its
identity for the same reason the C compiler joins the others'.

The identity is a SHA-256 over the inputs: the upstream archive's digest, the manifest, this build
script, every patch file, every added source, the startup entry, and the compiler and environment
the build honours. The first sixteen hex characters name the directory the package is installed
in, so the same inputs land in the same place and a second run reports that nothing changed.
Change one byte of any of them, or build with a different compiler, and the identity changes with
it. For a package whose own source is Rust the toolchain is pinned by name for the whole build, so
the compiler the identity records is the one that ran, and the flags it honours are recorded beside
it.

The identity names the inputs a package was built from rather than the bytes it produced. fish's
build records the directory it was built in, which is a fresh temporary one each time, so two runs
from the same inputs give the same identity and the same install path rather than an identical
file.

Packages are installed outside the repository, under `~/Library/Caches/kalareach/shells/` on macOS,
`%LOCALAPPDATA%\KalaReach\shells\` on Windows and `${XDG_CACHE_HOME:-~/.cache}/kalareach/shells/`
elsewhere. A process a service manager starts
gets its own privacy identity on macOS, and one that opens a path on a removable volume makes the
operating system ask the person for permission first, so a built shell lives on the internal disk
where a session can start it without a dialog.

Beside the binary is `kr-shell-identity.json`, which is what the package declares in its handshake:
the executable, the upstream version, the editor ABI, the integration version, every published patch
with the upstream revision it was rebased onto, the module tree with each module's ABI, the five
declared mechanisms, and the build's own inputs and compiler. The record also states what the
shell's own test suite did, and holds as `build.inputs` the exact text the identity is a digest of,
so which of the inputs were the tree's and which the machine's can be read back line by line.

The record also holds `flags`, the arguments a host starts the shell with: one list for the
interactive startup and one for the login startup. The build copies them from the package's pinned
`manifest.json`, as the PowerShell publish does, and the release check refuses a package whose
record differs from the pins. The handshake does not carry them, because they say how a host starts
the shell and not what the shell is.

The manifest's compilation flags are part of the package rather than a local preference. Zsh
writes some of its configure probes in pre-C99 style, and a compiler that rejects implicit `int`
answers "missing" where the truth is "did not compile": that is how a build ends up with
`BROKEN_POSIX_SIGSUSPEND` and a shell that hangs on every command substitution. The manifest pins
`-std=gnu17` and the two warning flags that keep those probes compiling.

A package is built on one machine and installed on others, so none of its native files may depend
on a library that only the builder had. fish builds its own PCRE2. Bash is configured with
`--disable-nls`: it looks for its message catalogues under the prefix the build named, which a
moved tree no longer has, and on a runner whose package manager keeps gettext among the compiler's
default paths the executable would name that library. The cost is that a script's `$"..."` strings
are not translated, because bash does that through `gettext` and this build has none: they print as
written. Each shell's test file reads the load commands
(macOS) or the dynamic section (Linux) of every native file in the package, the executable and each
module or loadable builtin, and fails on a macOS library outside `/usr/lib` and `/System`, or a
Linux library outside the C library, the compiler's runtime and the terminal-information library.

There are two notes on that last field. Bash's `make tests` passes with these patches. Zsh's
`make check` runs 64 scripts and, for 5.9, one of them, `A04redirect`, failed on macOS on arm64 over
`print foo >&-`, which writes to a closed descriptor and prints where the test expects silence. An
unpatched 5.9 built from the same tarball and the same flags failed the same single script, so a
release's own suite can fail on a platform for reasons that have nothing to do with the patches. The build script runs
each suite in its own process group, ends it at a bound, records the outcome and its summary line in
the identity, and carries on; `--require-upstream-tests` turns anything but a pass into a build
failure, which is what continuous integration uses on Linux.

## The licence position

The repository is BSD 3-Clause. Three of these directories are not, because they are built from
other people's shells:

| Path | Licence |
| --- | --- |
| `shells/zsh/**` | The Zsh licence, in `shells/zsh/LICENSE` |
| `shells/bash/**` | GNU GPL, version 3 or later, in `shells/bash/LICENSE` |
| `shells/fish/**` | GNU GPL, version 2, in `shells/fish/LICENSE` |
| `shells/psreadline/**` | BSD 3-Clause, because nothing upstream is copied or patched |
| everything else, including `scripts/build-shells.sh` and this document | BSD 3-Clause |

The patch files change each shell's own source, and the sources under `src/` are compiled into that
shell, so both travel under the licence of the work they join. The added sources and the changes the
patches make are Copyright (c) 2026, KalaReach contributors, who license them on those terms as part
of each package.

No code under any of those licences is compiled into a crate. The crates speak to these packages over a
socket and share nothing but the wire format, and `crates/kr-shell-integration` is a pure contract
library with no link-time dependency on either shell.

## What is not here

Running the PSReadLine module on Windows, where the endpoint is a named pipe and the console has no
line discipline to name an end-of-file character, so that the module reports the gesture as disabled
at its first prompt, is qualified separately.

Signing the built executables and modules, and qualifying the hardened-runtime loading
configuration they are signed for, belongs to packaging rather than to the build script here.
