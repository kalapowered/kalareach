# `kr setup`: the host's guided first run

`kr setup` takes a host that has just been installed to a host that is ready to use. It runs a fixed
list of steps. Each step says in one line what it does before it does it, reads what is already
done, and says what it did. Setup runs the program's own commands (`kr shell install`,
`kr host startup`, `kr host network`, `kr skill install`, `kr host terminal-profile install`) as
children of the same `kr`, each with one fixed argument list. It changes nothing a command of its
own would not change.

## What it never does

- It does not run as root. Run as root, it says so, changes nothing, and fails. The files it writes
  are the files of the account that runs it.
- It does not run on a system without a host. The host runs on macOS and on Linux.
- It does not install a login item, change the sleep policy or start the daemon in this build.
  Those steps are listed, print `comes with the next part`, and do nothing.
- It never appends to a file outside the person's home folder, and it follows no link that leaves it.

## The steps

| Step | Name for `--skip` | What it does | Question | Default |
| --- | --- | --- | --- | --- |
| 1 | `check` | Reads the system, the program store and whether Git is installed. On a Mac without Git it names `xcode-select --install`. It never blocks. | none | |
| 2 | `path` | Appends one marked block to the profile of the shell in `$SHELL` so that a new terminal finds `kr`. Skipped when a `kr` is already on the search path, as a package manager's is. | yes | yes |
| 3 | `shell` | Runs `kr shell install`. | yes | yes |
| 4 | `startup` | Runs `kr host startup --set standalone`. A start you chose before, `standalone` or `service`, stays as it is. | yes | yes |
| 5 | `network` | Runs `kr host network --join`. Offline, or behind a proxy that refuses, it prints the command to run later and goes on. | yes | yes |
| 6 | `start` | Comes with the next part. The daemon starts before the questions about starting at login. | none | |
| 7 | `login` | Comes with the next part. | none | |
| 8 | `agents` | For `claude` and `codex` found on the search path, runs `kr skill install --agent <agent> --scope user`. | one for each agent | yes |
| 9 | `terminal` | For each supported terminal program that is installed and has no profile, runs `kr host terminal-profile install <terminal>`. | one | **no** |
| 10 | `pair` | Says how to get the phone app, waits for Enter, then runs `kr pair`. See below. | Enter | |

Before the first step, setup says that an interactive `kr` command reads the update pointer once a
day, that the site sees the address the read comes from and the time of the request and nothing
else, and the two ways to stop it: the configuration value `updates.check` set to `off`, or
`KR_NO_UPDATE_CHECK=1` for one command.

A step that fails does not stop the run. The run ends with a failure status and each failed step
names the command to run by hand. A network step that could not reach the service is "not done
yet" and does not fail the run.

## The pairing step

The step prints one line, "Install the KalaReach app on your phone: open
`https://reach.kala.to/tester` on the phone.", and waits for Enter. Then it runs `kr pair` as one
child that holds this terminal's own input, output and errors, and reads only how the child ended.
The word you type and the value the phone shows are typed in `kr pair`, never in setup: nothing is
piped, no pseudo-terminal stands between, and no output is captured. With `--yes` or `--json`, and
inside a KalaReach session (`KR_SESSION` or `KR_ATTACHMENT` is set), setup stops before the step and
prints `kr pair` as the command to run.

## The profile block

The `path` step writes one block, once:

```sh
# >>> kalareach: kr on the search path >>>
export PATH="<directory of kr>:$PATH"
# <<< kalareach: kr on the search path <<<
```

The directory is the store's `current/bin`, which an update keeps pointing at the newest release.
The profile is `.zshrc` for zsh, `.bash_profile` for bash on macOS, `.bashrc` for bash on Linux,
`.config/fish/config.fish` (with `fish_add_path`) for fish, and `.profile` for any other shell.

The write only appends. No earlier line changes, the file keeps its mode, its owner and its
identity, and nothing is removed. A second run finds the block and writes nothing. A profile that
is a link into the home folder is followed. A profile, or a folder above it, that is a link out of
the home folder is refused, and nothing is created below it. A directory name that a quoted profile
line cannot hold safely (`"`, `$`, a backtick, a backslash, `!` or a line break) is refused too.
The two marker lines are what a removal finds the block by.

## Options

- `--skip <step>`, repeatable, leaves a step out. A name that is not a step is refused.
- `--yes` asks nothing and gives every question its default answer. A step whose default is no, the
  terminal profile, does not run under `--yes`.
- `--json` prints one document, `{"ok": ..., "steps": [{"step", "outcome", "detail"}]}`, and needs
  `--yes`: a script cannot answer questions. Without `--yes`, setup needs a terminal to ask in.

## The record

Setup keeps `setup.json` in the host's state directory: the steps whose work stands, each with
the word of its outcome, and the profile file that holds the block. It is a summary for the person
and for "already done". Nothing removes by it: each integration keeps a record of its own, and a
removal finds the search path block by its two marker lines. A step that was declined, skipped or
failed leaves no entry, and a missing or unreadable record counts as an empty one. The `network`
step reads the record to tell a join made earlier by setup.
