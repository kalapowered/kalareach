# The companion application

This is the desktop application in `apps/companion`. It shows the attention inbox, the sessions on
each host, the semantic conversation and the raw terminal, and it reaches a host through the same
native client library the command line uses.

## What it is made of

| Part | Where | What it owns |
| --- | --- | --- |
| The interface | `apps/companion/src` | Every screen, in TypeScript and React |
| The native backend | `apps/companion/src-tauri` | The connection, the named commands, the boundary |
| The shared client | `crates/kr-client` | Sessions, cursors, projection, drafts, uploads |

The interface reads protocol values and writes protocol parameters. It holds no connection, no
socket and no path. That is what lets the same screens run on the desktop, where the commands reach
the native backend, and under test, where they reach a host that answers without a machine behind
it.

```text
  the window                      the backend                    the host
  ────────────────────   invoke   ──────────────────   kr-client  ────────
  session_list        ──────────▶ Method::SessionList ──────────▶ session.list
  agent_prompt_submit ──────────▶ Method::AgentPromptSubmit ────▶ the session's own worker
  open_external       ──────────▶ the scheme policy, then the platform opener
```

The agent's methods are each session's own. Native code reaches a session's worker over that
session's own link, the one the terminal view's input already takes, and checks that the process at
the other end is the session's worker before it sends anything; the worker checks this device's
rights itself. A read of the agent names the session and the instance, and a mutation also names
the binding revision the person saw, so an action prepared against a conversation that has since
moved is refused rather than applied to the new one. The attention inbox, review and change sets,
sharing and packages are the daemon's, through the host's local door, and a session's retained
output is read from its worker while it runs and from the daemon's archive once it has ended. An
operation whose parameters or result the protocol does not publish has no command, and the page
refuses it with `UNSUPPORTED_SCHEMA`.

Questions in a session are owned by that session’s worker. When the host is on the same computer, this page can simply read questions and answer them using the same link as the agent uses to call it. When the host is on another computer that this one is paired with, the host’s daemon will pass questions from its worker to this one, using the rights it was given when the pairing was established. Each question shows the program the worker verified, with the full path of its executable and its process. Beside that it shows the name the program has given itself, which is not verified. An answer commits on a completed press and names the revision the person saw. If the question changed while the person was typing, the first press says so and a second press sends the answer. The worker resolves a question once, for whoever answers first. If another device answers first, or the question expires or is withdrawn, the page says how it ended and keeps what the person had chosen until they dismiss it, whether or not they pressed Send.

An answer is recorded on this device before it is sent, with the identifier it goes out under, in a directory for each environment. If the answer cannot be recorded, nothing is sent and what the person wrote stays in the form. If the host does not confirm that it has taken the answer, either because the connection to it has ended or because the worker has said nothing for twenty seconds, the record stays and the page says so. A new answer replaces the answer kept earlier for its question when it is recorded. If the host then refuses it in its own word, the new answer stays kept while an earlier send of it is unsettled, and otherwise no answer is kept for the question. A refusal because the question ended or was answered removes the new answer once the host could say what became of each earlier send; if it could not, the answer stays kept. Only the person sends a kept answer, and only to the host it was given to.

When that host is reachable again, its questions are read and the host is asked what became of each send the answer went out under. The page then says whether each kept answer can still be sent. If the host took a send while the reply was lost, the answer is shown as taken, is not sent again, and stays shown until the person discards it. A press of Send on a kept answer that finds this says so, names the send the host took, and leaves the answer shown. A new answer that finds it says the same and removes the kept answer. When the press had already sent an answer of its own, the notice adds that the host refused it because the question was answered. An earlier send the host refused is shown with the code its receipt gave. If the host has a send and has not finished with it, the answer is shown as waiting. If the question ended or changed, the answer stays kept, with what became of the question, until the person discards it.

A send whose outcome the host could not establish is shown first. The host refuses a later answer until that send is named, so the press that follows names it. An answer given while such a send has not been shown sends nothing, says so, and keeps the form, and the next press sends it. When the host takes an answer to a question, the connection to the host stops holding the earlier sends of answers to that question, which no later reading of the host would settle; the earlier sends of answers to other questions stay held. At most eight sends of one answer stay unsettled. Each kept answer names its session and, when the host can say, its question. All operations that change the kept answers take a lock shared among all windows of this application, so a second window cannot lose one or send one twice.

The command line and the application keep the answers they could not deliver in separate stores, and the two share nothing. (The phone has no command line so only has the application's store of answers.) The host will only accept the first answer it receives to any given question. If the host receives an answer to a question from one store of answers, it will not accept an answer from the other store of answers.

A failure the page shows says the host's own words and, where its code maps to something the person
can do, that action after them: pair the device again, sign in, update, wait, refresh, check
whether it went through, or change a setting. The client library says a host's refusal as its code,
a colon and the host's words, and the page leaves the code out. A failure whose code asks nothing of
the person says the host's words alone. Native code names the action by its key, and the page's
words for each key are the client library's own. Native code also gives the page the retry category
of the code (`retry`). The page shows a send the host refused for now, a `transient` code, as "Not
taken for now": its text goes back to the composer, and it is not counted among the actions waiting
for a receipt. Only the host's definite word shows a send as refused. A refusal the application
makes itself, for a cause it knows (a size limit, a dropped folder, input the program cannot read, a
call or a verification this device cannot make), names no action: its words say what is wrong, and
no update, wait or setting would change it.

Native code tells the page about changes through listeners: the connection's state, the host's
events, where the account stands, pairing, owner confirmations and dropped files. The shell
registers a listener asynchronously and drops whatever it publishes before then. Each listener
therefore resolves only once it is registered, and a screen reads the state it follows only after
that, so no change can fall between the two. Nor does a screen show an answer once its listeners
have stopped, or when they could not be registered. A change that arrives before the read's answer
is at least as new as that answer, and the screen keeps it. A screen that reads again, on a change,
a retry, a refresh or an action, shows only its newest read's answer, and the raw terminal view shows
nothing it read for a session it has left. The host announces no new entry in an agent's history,
no change to the attention inbox and no new request an agent is waiting on, so a screen that shows
one reads it again while the page is shown: on a cadence, and at once when the page is shown again
or the host is heard to be back. It has one read on its way at a time, and a read asked for
meanwhile, as after an action, follows it. The inbox and review state are read page by page, and
a list the bound cut short says the host holds more. The conversation reads each agent's history
from the entry after the last one it holds, and counts what the host says it withheld from this
device once however often it reads. An entry withheld after a read passed its place can go
uncounted, so the count is a lower bound and says "at least". A worker of this release does not
count the entries before this device's history bound, and a worker of an earlier release does.
An agent's history goes with it when it ends, so the conversation says when
one it was reading ended before its last entries were read. The conversation shows a package's nodes when a host sends them, and a node already held is replaced only by a newer revision of it. This host sends none: the worker reads and drops the documents a component draws, so no package node arrives on the event stream and the conversation shows none.

A button that a package shows, when a host sends the node that holds it, runs that package's action on the session's own worker. The call
names the package that recognised the agent, the action, the agent's instance and the binding
revision the person saw, and it carries no arguments. The worker checks the action against the
rights this device holds. The conversation records which instance and binding revision each node
revision was drawn under, and keeps the record with the revision, so it survives a visit to the
terminal and back. The button sends nothing, and says why, in these cases: no live agent has been
read; the node arrived before the agent was read, or the agent has moved to another conversation
since it was drawn, in which case the button works again when the package draws it again; the
control declares a parameter, or sits in a form with fields or an entry that takes a file, because
the conversation cannot take that input yet; or the document does not say what the action takes.

### Chat and Output on the phone

A session has three views: the conversation, the raw terminal and its output.

At the shell prompt, tap "Chat" on your phone. (If no agent is running, tap "Try Claude Code" or
"Try Codex CLI" if offered under "Run in Terminal", which opens "Terminal" and attempts to
launch the agent.)

With an agent running, tap "Chat" and scroll to the bottom. Slash commands are listed only if
the agent package provides them for the installed build. Neither package in the tester catalog
provides a list of slash commands. With access to the live screen, tap a listed slash command.
This opens "Terminal". The command is not entered or executed.

Tap "Terminal", then "More keys and options" (three dots), then "Output". (If "Open the output"
appears in "Terminal" when the live screen is unavailable, tap it instead of the three dots.)

Let’s say your shell prompt prints the time and updates every 30 seconds, from 09:00:00 to
09:02:00. Only the time changes. "Compact" ("Last" when space is limited) displays just the
09:02:00 prompt. Tap "Show 4 earlier versions" ("Show 4") to see all five, then
"Hide 4 earlier versions" ("Hide 4") to hide the first four. "All versions" ("All") shows all versions of all
groups in the loaded output.

The output view reads
what the session wrote, as the host keeps it, with `history.page`: from the live end, a page at a
time with a cursor and a byte bound, towards older output as the reader scrolls up and newer output
as they scroll down. A pane whose text is short reads older output by itself until the text fills it, the
window has no room for another page, or it has made eight requests. It holds a bounded run of
pages and lets pages go from the far end, and once the text fills the view, the text the reader is looking
at stays where it is as pages come and go. It shows the text the session
printed, decoded across page boundaries, and leaves out what a terminal would act on: colours,
titles, cursor moves and clipboard writes. Where the host no longer keeps output it says so, and
why. Over a host this device is paired with, the host serves the output the device's grant reaches,
from the first of it, and the view says that the output before it is not available to this device
rather than that the host kept none; a session that has written nothing the grant reaches says so
too. Each view keeps its own place across a change of view: the conversation and the output return
the reader to the node or page they were reading, or to the live end if they were following it.

On a phone screen, Output fills the area under the two tabs. Output hides the composer, and if
you tap "Chat" while an agent is still bound to the session, the composer will reappear with your draft text. There the output is read under the screen's opening, so it is the output the grant the session was opened under reaches: nothing is read until the host says the opening is open, an answer to a read made under an opening that was replaced is not shown, and what was read under another grant is cleared when the session is opened under this one.

A session exports two files, each where the platform's save dialog puts it. The semantic archive
holds each entry of every live agent's history as the session's worker gives it, with its time, at
the session's own size, and declares the entries that the host counted as withheld from this
device, when it counted any, the ones cut short and the ranges the host no longer kept. The
recording holds each screen the raw terminal view drew while it was open, when it drew it and at
the size it drew it, and plays back at the last size. A screen is written as positions and
colours, never as the bytes the session printed. The recording
keeps at most 2,000 screens and 8 MiB of drawing, counted in bytes of UTF-8, and declares the
earlier screens it let go, a screen larger than all of that, and the screens drawn at another size.
Every colour is drawn as the view resolved it through the session's palette; the cursor's shape and
colour, and underline styles other than single and double, are declared rather than drawn, because
a player draws those in its own. Before the terminal view has drawn, there is no recording to
export.

A session is created from the session list, in a directory the person names, with its shell chosen
first. A managed shell is the host's qualified package: Ctrl-D at an empty prompt detaches the view
(PowerShell on Windows reports no such key, and in its Vi command mode Ctrl-D ends the shell
instead), and the host reads the shell's editor, so it knows when the prompt is empty. A stock shell is the
system's own, for compatibility: Ctrl-D does what the shell does and can close the session, and the
editor is not read. The host describes a session's launch surface, and the terminal view reads it on
its own link, the one that holds the session's input.

When you’re on the phone, and there’s no agent active, shortcuts for running commands in
Terminal can show up in Chat. They’re all from packages on your computer. If your phone may
manage your computer, your computer checks each program on the search path that `kr` last sent,
and a shortcut for a program it does not find is left out. Chat and the shortcut row in Terminal
draw no shortcut until that check answers, or for five seconds at most. A phone that may not
manage your computer, a share, a computer with no search path from `kr` yet, and a check that
fails or runs past five seconds all show every shortcut. Where the computer finds no program for
any of them, Chat says “No agent found. Installed one? Run kr in a terminal.” After you install a
program, run `kr` in a terminal on your computer. A program that your shell reaches only through
a function, or on a path that only one terminal has, shows no shortcut, though it would run.

Your phone can take control if the input is free, and submit
the command in the terminal only after the host verifies that the prompt is empty. Look in the
Terminal to see what happens. The shortcut row in Terminal disappears when the software keyboard
opens or the window leaves too little room.

On a paired phone that’s allowed to manage your computer, Chat can also offer “Set up Codex
CLI”. This opens a separate review of the plugin permissions. If the setup list was empty when
you installed a program, tap “Refresh setup” to check again.

On the desktop, the terminal view will try to submit commands if the host verifies the prompt is
empty and you have control of it. In the conversation view, it only describes the options. If
you’ve saved commands, they’ll appear in a group of their own (see "Saved launch commands"). On
a stock shell, you just have to type them yourself. On the desktop, it’ll tell you what to type.

Where the host does not serve the read, the screen says that starting something is not available
on that host. Attaching, detaching, closing, file transfer, agents and the terminal work in both
shells. On the desktop, the creation sheet will show the
managed shell side by side with the stock shell before anything exists. A stock shell is labelled as
such in the session list, in the session header and in the session settings, and in the list on the
phone. A managed shell the host
cannot qualify is refused with the host's reason; a stock shell is created only when the person
chooses one. The sheet starts on the shell the host says it creates when nothing names one, which is
the mode in the host's configuration and otherwise the managed shell, and it says which of the two
that is; a choice made in the sheet is for that session only. The creation sends none of this
device's environment: the host decides what the session starts with.

Each row in the session list will display the name that has been provided by the host. Until the host provides a name, the session directory name will be displayed instead. A title the host made from the session's metadata will be shown with no label. If the session has been pinned with a name, the name will be displayed next to “Pinned”. If the local model has written a title for the session, it will be displayed next to “Generated”, with the line the model wrote about what the session is doing below it. If that line is out of date, or there is a newer line waiting, a line will be included saying so. For each session listing displayed on screen, and a buffer above and below, the host will be asked for this information, and again every thirty seconds while the list is shown. If the user is searching, all session listings will be asked, so that the search can be run against the titles. If a read fails, the row stays as it was.

Each row also names the application in the foreground of the session, in a column of the desktop's list and in the detail line of the phone's. The name is the one the worker reports. A session at a shell prompt says "Shell", a session whose program the worker has no name for says nothing, and a closed session says "None" in the desktop's column, because what ran in it is not known any more.

Setup offers session descriptions from the host's own answer. Initially, the card will display the size of the download, as well as the source of the download. It will also say that no account is needed. Once the user presses the download button, the progress of the download will be shown in the card. If it fails, the reason for failure will be shown. The card also contains a button to cancel the download, a switch to turn session descriptions on or off, and a switch to allow them on battery power. All of these will require the host to perform the action, and the card will display the result given by the host. If the host has paused inference, for example because it is on battery power, the card says why. When the host refuses a change, the card displays the refusal in the host's words. If the host stops answering while a fetch runs, the card keeps what it last read, says that it is the last read and that the download may still be running, and keeps the button that cancels it; it goes on asking, while the card or the summary at the end of setup is shown, until the host answers. A press on that button goes out like any other, a refusal shows in the words it came with, and the button stays. The host's answer to a press is shown as its word on what the press did: a download it says is cancelled shows as cancelled, and an answer that says the download still runs, or carries no result, leaves the card as it was, not confirmed. The summary at the end of setup shows the same state in the same words.

A draft keeps the conversation it was written for: the agent's instance and the binding revision the
person wrote to. If the agent moves to another conversation while the draft is on screen, the draft
is conflicted and nothing sends it on; the person chooses whether it goes to the new one. A draft
written before the agent was read keeps the first conversation it learns.

A file dropped onto the window or pasted into the composer, when files are offered, is on the draft from that moment. The application sends it to the host running on this computer through the transfer service, and it stays on the draft whether the sending succeeds or fails. When a file is dropped, the platform gives its path to native code directly, so the page never holds its bytes. When a file is pasted, it goes to the page, which hands its bytes to native code if the file is at most 64 MiB, and native code sends it by the same upload. When the host has made a small picture of an image, that picture is shown next to the file's name.

Files are offered only while the application is in contact with the host and holds the rights to upload a file and to send a prompt. The desktop layout offers none over a host that this device is paired with. A phone reaches a host only by pairing, so its pickers are offered while it is in contact with that host and holds both rights, and are disabled otherwise; while a host is connected the reason is shown next to them. A phone hands native code one picked file at a time, across every session, and refuses a file larger than 64 MiB on iOS or 48 MiB on Android when it is picked. Native code sends the file to the host in chunks and keeps it across a lost connection.

Once a file is uploaded to the host on this computer, the application binds it on that host as a manual terminal workflow and shows the path the host gives, with the time that path stops holding. The path can be selected and copied. It is not quoted for any shell, so the person quotes it for their own shell and gives it to the agent in the terminal. The application inserts nothing into an agent's composer. If the host refuses the path, or does not say whether it gave one, the file stays on the draft, the screen says so in words, and a button asks again.

A prompt sent from a draft to the host on this computer carries its text only, so a draft that holds a file is not sent until the person removes the file. A paired phone shows no file path. If the prompt has files, **Send** and **Queue** name the draft in the request. The host can record the prompt before the agent connection refuses it. This is not a way to send the message text or files to the agent via either of the current connections.

On the phone, the text-only channel offers only **Queue**. If the prompt has files, press **Remove** if the prompt is refused. If a **Review draft files** screen appears, check the file names and sizes. The screen offers only **Clear draft files**, a request to the host, and **Back to draft**, which keeps the files. To drop the files from the composer without asking the host, press **Back to draft**, then **Remove from phone** in the line above the field. The draft text and host record remain. After removing all files, press **More ways to send**, then **Queue**. A queued text prompt does not indicate that the agent has received the prompt.

Nothing that needs a right is offered before the connection has said what it
may do. The launch surface is read again every few seconds while a session is on screen, when the
person takes control or gives it back, and after a launch.
On desktop, if the prompt changes, your shortcuts won't work until you've reviewed the new
prompt. On phone, Chat will use the prompt that was verified when you used the shortcut (or the
first Terminal verifies if Chat had no verified prompt). The phone cancels the attempt if it detects a
change to the prompt, input buffer or working directory before submission. It also cancels a
pending shortcut if the app pauses or loses contact or input permission.
Using the control switch or replacing the terminal view also cancels a pending shortcut.
A launch quotes the
prompt generation and the buffer revision of the newest read, and the host refuses a quote that has
gone stale before anything is typed; every button is then disabled until the surface is read again.
A launch whose outcome the editor could not confirm is not reported as nothing typed.

On the phone, a host that stops answering while the session is in front detaches the session's draft from the conversation it was written for, as a suspension does: the text, its revision and its files are untouched, the composer says the draft is kept here and is not in contact with the host, and Send is off. When the host answers again and the conversation is unchanged, the draft is bound to it again; a draft written for a conversation that has moved on is the person's to settle. If a **Send** button is available, use **Send** on either the terminal screen or the conversation screen. The placeholder in the terminal screen and the conversation screen are the same.

Drafts are kept on this device as they are typed. The application writes each change to a store of its own that outlives the window, so a draft is still in its composer when the application is closed and opened again, when a tab is closed and opened again, and while the host is out of reach. The composer waits for the store to be read, so nothing typed can replace what was kept. If the device cannot open the store, drafts are kept in the window only, the person is told, and a button tries the store again. A draft is never replaced because another window of the application changed it first: the stored draft stays as that window left it, this window’s text is kept beside it as a separate draft, and a message says so. If a draft is removed from the store by another window, the next time the text is modified it will be stored as a new draft. A prompt sent from a draft takes the stored draft with it, as it stood when the person pressed Send, and what is typed after that is a draft of its own. When a host acknowledges that it successfully applied a prompt, the app may clear the matching draft record. If the host refuses the prompt, or nobody knows what became of it, the text goes back to the composer when the composer is empty. When the person has written something new since, the text of the prompt stays a stored draft of its own and is listed under Kept drafts, so neither text replaces the other. Files on a draft are kept as completed uploads, without their previews.

A “Kept drafts” section appears under Sessions when there are drafts that no composer shows: one whose session has gone, one whose conversation changed so that the person has to say where it goes, a second draft of a session that already has one, a copy kept beside another window’s draft, and the text of a prompt the host did not take. It appears on both the desktop and the phone, and on the phone the recovery banner leads to it. Each draft can be moved to a session the person chooses. When its own session is listed it can also be put in that session’s composer, and what the composer held stays as a draft of its own. A draft can be discarded. Nothing there sends anything. If there are any drafts that this version cannot read, they will be kept in the draft store and the number of unreadable drafts will be shown in this section. This section will also be shown if the host is not available, although moving a draft to a session will require the host to be available in order to fetch the list of sessions.

If the prompt is too long to be stored, and it wasn't taken by the host (or nobody knows if it was or not), it will be held only in this window. It will appear in the "Kept drafts" list as held in this window only, and it will be lost if the application is closed. However, it can be copied. Also, when its session is listed and its composer is empty, the text can be copied to the composer, to be shortened and sent again. It will remain in the list until the person removes it, as it cannot be stored in the composer due to its length. However, check if the prompt was taken by the agent before sending it again.

Only one of multiple windows holding the same stored draft may send it. Pressing Send saves the stored draft once, at the version the window holds, and only the first window to do so sends the prompt. A window that finds the draft changed or gone is told that another window holds it, sends nothing, and keeps its text. If the store refuses the save for another reason, the window will send the prompt and keep the text in memory. This holds as long as the store is operational.

While the outcome of an action is unknown, the desktop app does not allow ordinary prompts, steers or queued messages in that session. Retrying the same prompt may duplicate that action. An interrupt is still sent. A send that fails with the host's word that it cannot say what became of it (`OUTCOME_UNKNOWN`) ends the same way as one the host answered with only the action's identity: the action has an unknown outcome, the text stays with the person, and the hold stands. Only a definite word, or a refusal for now, hands the text back as one the host did not take. While a message remains pending, the mobile app does not allow ordinary sends. An unanswered **Stop** does not block messages or file operations, even after restarting the app. If the outcome is unknown, the phone may let you write a separate message. Closing the tab and opening it again does not lift the hold on the desktop, and a request that was still on its way when the tab was closed is held too. A record that arrives after the tab is closed still settles its action. While the conversation is open on the desktop, or the session is open on the phone, and the host is reached, the application reads what the host recorded of each action that has an identifier and no outcome. On the phone the read goes over the session's own link, under the screen's opening, and only while the host says the opening is open. The first read is at once, the next follows four seconds later, and each wait doubles up to a minute while nothing changes. A hidden page, and a view that has been left, read nothing. The waits start again when the person opens the session, comes back to the page, or sends another action. The check of a paired file prompt reads at once when the person comes back to the page, and keeps its wait. A response showing the host applied, refused or rejected an action only clears the block for that action, even if the response arrives later. A record that says less never does.

If you have checked the earlier action and want to try again, press **I checked; send anyway** if available. The reason says that the earlier action may still run, so the work can happen twice. The press sends a new action and never repeats the earlier one. When the press names an earlier action, it first reads that action's record. It also reads each unknown prompt kept from before a restart that this run has not read. If one cannot be read, nothing is sent. If the host answers that it holds no record of the action, that is an answer: the request names nothing for it and the host decides. If the record still says unknown, the new request names that action and the revision the read shows, which is how the worker knows the person looked at it: a worker refuses a later prompt while an action of the session is uncertain, unless the request quotes the newest uncertain action and the revision of its record. If the record now says applied, refused or rejected, nothing is sent: the application shows what the host recorded and the person decides again, because a prompt sent past an applied one could run the work twice, and a refused one is a result the person has not seen. When an ordinary text prompt’s receipt check fails, the app may quote the most recent unknown receipt revision that it read for that prompt in the current run. On the desktop, if the host reports that the prompt is in progress, the request to send an ordinary text prompt does not include the receipt revision and the host decides whether to allow it. This does not apply to a file prompt check from the phone. If that record changes after the read, the worker refuses the request, the application reads the record again at once, and the next press quotes what it shows. If the person changes the message or its files while the record is read, or leaves the conversation and opens it again (on the phone, leaves the session and opens it again), nothing is sent and the next press sends what is there. On the desktop every action is listed with its status. On the phone the newest action is shown beside Send, and each earlier action that is not finished is listed under the reason with its own status, so the earlier action stays listed as unknown, except while the field is the program's keyboard. The button is offered only when every action that holds the session is of unknown outcome. If the first send is then applied, the words were done, and the text is not given back to the composer when the second send, to the same conversation, is refused or its outcome is unknown.

To check a file prompt, open the session through the same pairing with permission to view the session, upload files and send prompts. Tap **Check again** if the button is shown. Check every unresolved action. The mobile app does not allow retrying or sending prompts, including queued messages, when a host is still processing a previous prompt. If the check fails, the phone cannot use an earlier receipt revision to send the draft again.

For a paired file prompt, tapping **I checked; send anyway** starts a fresh receipt check. To send a new request for the prompt, the phone must verify that the outcome is still unknown. If the host has applied, rejected, or refused the prompt, the result will be shown without sending a new request.

A bind or a text edit whose answer was lost, or that was stopped, leaves the phone without a confirmed revision of the draft. If the host then refuses the prompt, the refusal ends only the link between that prompt and the draft. The phone reads nothing from the host to settle it and takes no revision: the text and files stay on the phone, the draft keeps the stopped state it was in, and the screen says that the host has not confirmed the draft and that the text and files stay. **Remove from phone** is offered on a draft that a prompt named, whatever the host said of that prompt except that it performed it, on a draft the host has not confirmed, on a draft held after a send, while a Clear is pending or unconfirmed, and after the host refuses a Clear. A restart forgets a prompt that the host refused, so after a restart the offer for that draft returns only when the host refuses a Clear. The press removes only the phone's copy of the draft and asks the host nothing, but the phone reads the draft while it is in contact with the computer: out of contact, the press says to reconnect and changes nothing. While contact is out the phone does not know the host as paired, so an offer that only a prompt of the phone gives goes, and an offer that the draft's own state gives stays. The draft's marker holds the action ID of the prompt that used the draft, and the press deletes it. The press names the marker's action ID that the phone saw, and the phone's store keeps a draft whose marker is another one. Before the press deletes the marker, something else must hold that ID: a row of the phone that waits on the host and names it, or the row that the marker's press made, under the same checks that link such a row to a receipt (one row, the same draft, revision, ordered files and destination, no share, no action yet, and the same method, Send or Queue, when the phone has read the action), with the rows saved on the device; or the host has said that the action is settled. If no row can hold the ID and the host has not settled it, or the device could not save the rows, the press stops, removes nothing and says that the draft stays. The phone reads the draft again after a prompt that the host holds without performing, so the first press names the marker. The host's answer that it holds no record of the action does not count as settled, because a request still in flight could arrive later: the press stops then too. The stop has no end of its own. It ends when a row of the phone names the action, or when the host says that it performed, refused or rejected the prompt; while the host leaves the prompt unknown, or the phone cannot read its record, the draft stays on the phone. A bind or text edit after the prompt strips the marker of its proof, also when the edit succeeds; an edit that the host refuses outright puts the proof back. A row that names the action keeps the ID through such an edit. The edit of **I checked; send anyway** can also happen when no row names the action. An edit that is lost with no row naming the action leaves a marker whose ID no read of the draft shows, so a press names none and the removal deletes that ID. When the press gives a row the action, the phone's check of that prompt by its action ID starts again and reads at once: that read asks for the prompt's record, not for the draft, and the press does not wait for it. The phone says that the computer keeps its copy and, while a prompt waits, that the prompt can still run. The press does not change the host's draft or its files. While a Clear is pending or unconfirmed the phone does not say that the computer keeps its copy: it says that the press sent nothing and that the earlier Clear may have worked, and, while a prompt waits, that the prompt can still run. **Clear** is a separate request to the host with its own answer. A refused Clear shows the host's list for another Clear and removes nothing on the phone. A failed or lost read of a receipt says nothing is refused.

**Known issue.** If the app stopped before sending, the phone does not have an action ID or the host never confirms the result, the original note and files can remain blocked in that session indefinitely. The phone does not automatically resend the prompt or clear the block on a timeout. **Remove from phone** is offered while the computer is in contact, but its press stops and the draft stays on the phone while no row of the phone names the earlier prompt's action or can take it from the marker, and the host has not said that it performed, refused or rejected the prompt; it does not end on its own while the host leaves the prompt unknown. The press does not change the host's draft. If you are unable to queue or send a separate prompt after review, use a new session.

An action ID lets the paired phone ask the host for the status of the action. Note that Claude Code does not send an acknowledgement for a message sent on its channel. The worker on the host can accept another message while **Queue** stays disabled in that session on the phone, even after you restart the app.

**Review earlier prompt** may be shown if the phone cannot confirm the outcome of the previous prompt. To send a different message, tap **Write a new message**. Type a message different from the draft and every other unresolved message in the **New message** field. The phone submits only the new text when you press **Send new message** or, on a **Queue**-only channel, **Queue new message**. To leave without sending, press **Back to draft**. If there is any text in the text box, the phone asks **Discard new message?** Press **Keep editing** to return to your new text or **Discard** to discard only the new unsent text. Writing a new message does not change the original draft. While you type, the phone can still clear the matching note and files if it verifies that the host applied the earlier prompt. If the prompt result changes, the new text will remain in the open sheet. Wait while the host is still processing an earlier message. Otherwise, tap **Review result** if offered before deciding whether to send. This will not send the message.

A prompt the host has only accepted keeps its stored draft until the host says it was applied or refused. A delayed confirmation that the host applied the prompt can clear the original note if its text and conversation are unchanged. The phone must identify that note. The same text in a different note is insufficient. If a second send of the same words, made before the host said so, is also said to be applied, nothing more is cleared, because the composer then holds what was written after the first. A send made after the host said so is the person's own. Text the person wrote since, and a draft that another window of the application changed, stay. A file the person added since also stays, finished or not, and a finished file stays stored with the composer's own draft. The text of the prompt is removed in the same way from the list of Kept drafts and from the text held in this window only. On the desktop, an action that is still pending when the application closes is forgotten, and the text of the prompt comes back as a stored draft that can be sent at once. The mobile app loads its record of pending requests, including requests that were in flight when the app was last closed. These requests have unknown outcomes. The mobile app also loads any processing status it saved for **Send**, **Queue** or a steer. A failed check or an older receipt does not lift that hold. A saved processing status cannot authorise a retry.

After a restart, a late receipt can clear a text-only prompt’s note from the composer or **Kept drafts** only if the host confirms it applied the prompt and the phone matches the note ID, saved revision, text and conversation. If the draft was edited back to its original text, the newer saved revision stays. A late receipt cannot clear the note if the phone has no record of the saved revision. A deliberate retry of the unchanged note moves the saved revision of both requests, and so does the save that follows a refused retry; a note the person edited meanwhile, even back to the same words, is not cleared. A paired note keeps its saved revision in the same way for a send made in this run. After a restart the phone cannot see an edit that the person made in the earlier run after the send and then undid, and a note saved by an earlier build has no saved revision to compare. Such a note is cleared when the host confirms the prompt and the note holds the sent words. Any other change to its words keeps it. If a send made in this run still held that draft when the host said so, and put the text under another one, the application looks in that draft instead. A draft that is another one, or that the person has since sent to another conversation, is left, whatever its words. A prompt that the device held no stored draft for leaves nothing to clear. If the store cannot be read when the host says so, the removal waits until it can be read, in the same run: if the application ends first, the text comes back as a stored draft at the next start. If a send made in this run before the host said so still holds the draft, the removal waits until that send has ended, then looks for the text where that send put it. If it finds none that matches, nothing is removed.

If the store will not remove the draft of a prompt the host took, the application writes the removal to a ledger beside the drafts, for the version it tried to remove. The next start makes the removal, so the text does not come back as a draft, unless the store still refuses or the draft has been changed since. A ledger entry belongs to one version of a draft. If the ledger cannot be written either, the removal is owed in this window only, and the text can come back at the next start.

Nothing claims contact, or its loss, before an answer says which. Until the first answer the
desktop's bar and the phone's say they are checking the connection, with no status dot, and a phone
session opened from a notification shows no banner about the host. A reason for a lost connection
that is empty or only spaces is no reason: the page takes it in as none, so both bars say they are
not in contact, and setup warns that no host is answering and that no reason was given.

Each raw terminal view, on the desktop and on the phone, reads the session's snapshot and says how
the host presents it: the session's output directly, or a viewport with the host's reason in the
host's own words. It reads the summary of its own attachment and no other, and a viewport whose
worker reported no reason says so, and is never shown as direct.

A view attaches only to a worker whose build it can read. A worker outlives an upgrade, and it
states its build and protocol version in its answer to the hello. The view reads that once the
worker has proved who it is, and attaches when the version shares this application's compatibility
level (the same major number and, below 1.0, the same minor number; the patch number never
decides). For a worker of another level, or an earlier one that states none, the view asks the
session for nothing: it ends, names this application's build and the worker's (a worker that
states none is named as an earlier build), gives the protocol versions it knows, and says to close
the session or open it with the application of the worker's build.

A raw view opens in view mode, which takes nothing from anyone: the program gets nothing from the
person, and the view moves its window over the session, up into the history, down the live screen,
and across a session wider than the view. On the desktop the wheel does it (Shift turns a vertical
wheel sideways) and so does a drag; on the phone, a one-finger drag. Four buttons, Up, Down, Left and
Right, move it a page at a time for a keyboard or a screen reader, and each is disabled where the
window can go no further. On a phone with larger text they wrap onto a second line.

Use “Take control” to take input from another view. A shortcut in Chat will only try to take
control if no one has control.
The view asks the session for
its one input lease, which takes the keys from whoever held them, and a window in the history comes
back to the live screen. While the session answers, the view says it is asking. Once it has control,
the program gets the wheel on both platforms, as wheel events at the session's cell under the
pointer, one turn for each row of scrolling, in the encoding the program chose, and only while the
program reports the mouse. A wheel never becomes arrow keys. On the phone a one-finger drag turns
the wheel the same way, once for each row the finger crosses, at the cell under the finger, and the
terminal keys go to the program; while the view watches, they are disabled. Over a program that does
not use the mouse, the wheel (and on the phone a drag) moves the window in control mode too; every
input first returns the window to the live screen. Control also ends when another view takes it, when the program starts reading keys in a form the
view does not send, or when the session refuses the view's input, and the view goes back to view
mode with a sentence on why. Every write under a lease carries its number in the view's input
stream, and after a refused write the view writes under that lease no more: taking control again
starts a new one. A view declares a terminal profile of its own, which the host has not qualified,
so it is always drawn a projection. The host's keyboard table gives that profile the encodings the
view's keys can be spelled in on every platform: the ordinary encoding, `modifyOtherKeys` at level 1
or 2, and the Kitty keyboard protocol's disambiguation and event types. A program that asks for
more, such as the Kitty protocol's report of every key as an escape code, keeps control from the
view, and the view says why.

The page names each key as its platform reported it: the key, the character it makes with nothing
held where the platform says so (Chromium's keyboard layout map, or else the key itself while
neither Shift, Caps Lock, AltGraph nor Option is held), the keypad key it is, the modifiers, the
locks, and whether it went down, repeated or came up. Native code spells the key through the
client's shared encoder in the encoding the program negotiated, and spells a release only for a
press it wrote in an encoding that reports releases. What an input method, dictation or a software
keyboard commits goes as text, once, when it is committed, and never as keys made up for it. A paste
goes as a paste, bracketed when the program asked for that. A chord with Command or the Windows key
stays the platform's, and so do Control-Shift-C and Control-Shift-V off Apple platforms. A key, text
or paste that cannot reach the program as it reads keys now, or before the view holds the session's
screen, does not go: control stays, and the view says why until a key, text or paste does go, in the
mode's sentence on the desktop and above the field on the phone, where it stays in view with a
software keyboard up. The page sends each input once native code has answered the one before, so
inputs reach the program in the order the person made them.

On the desktop the program's keyboard is an invisible field at the cursor's cell, where an input
method opens its candidates, and what the input method composes is drawn there in the session's
colours until it is committed. The field comes next after the mode button in keyboard order, a click
on the terminal that selects nothing puts the focus in it, and the terminal shows a focus ring while
it has the focus. Tab and Shift-Tab go to the program. Control-Tab and Control-Shift-Tab move the
focus to the next control or the one before, and stop at the first and the last. When control or the
view ends and the focus was last in the field or on the mode button, the focus goes to the mode
button, or to Attach again once the view has ended. Focus on Attach again goes to the mode button
once the view is open again, whether the person pressed it or the view opened again by itself,
unless a pointer pressed it: a pointer's press leaves the focus where the pointer put it.

A drag belongs to the view it began in: taking control, the view ending or the session changing
ends it without sending what it had not sent. The page never decides where the window is. Native
code sends one viewport report at a time, settles each move on the screen the host names for it, and
tells the page a move is settled only with a screen that holds it. Until then the page draws its last
screen shifted to where the waiting moves will put the window, so a move shows at once, and a drag
follows the pointer to the pixel. The footer says where the window is.

A size counts as sent only once the host has answered it, by accepting it or by a definite refusal.
When the host refuses it for now, or cannot say what became of it, the newest size is said again,
even if the page has measured back to the size that was sent before. It goes at once when the page
measured or moved while the report was on its way. Otherwise it goes with the host's next word, up
to three times in a row, and then with the page's next measure or move. A move the host refuses for
now, or cannot say what became of, is settled as not taken and is not made again: the window is
where the next screen puts it.

A session fits a window as narrow as 320 px. Its actions move below its title, in the same order
and at the same size, a long name or directory wraps whole, and the terminal's badges and footer
controls wrap inside the terminal.

While a phone shows the terminal, the composer under it folds into the terminal's bar. The mode, the
zoom and, in view mode, the four moves take one or two rows. The status takes two lines, one for the
warnings and where the window is and one for what the mode does and how the host presents the view,
each cut short until More shows all of it; a screen reader reads all of it either way. Then come the
terminal keys, and the text field as one line with Send beside it. Attachments are added in the
conversation. While the view controls the program, the field is the program's keyboard, in the same
place and at the same size: the draft waits for control to end, Send goes with it, and the field
says Type to the program where a placeholder would. A tap on a terminal key is the key's press and
its release, with the modifiers the row holds for it, and it leaves the focus in the field, so the
software keyboard stays up; a key a hardware keyboard reports as a key takes the row's modifiers
too, and what an input method turns into text, as Android's does with a hardware keyboard's letters,
neither takes them nor lets them go. In the field Control-Tab and Control-Shift-Tab move the focus
on or back in either mode. When control or the view ends and the focus was last in the field, on a
terminal key or on the mode button, the focus goes to the mode button once the bar is back, or to
Attach again once the view has ended, unless the person has put it on another control first;
Attach again does the same once the view is open again, unless a pointer pressed it. While a
software keyboard covers part of the session, the bar gives way to the terminal, its keys and the
field, and the field sits on the keyboard's top edge. The terminal keeps at least four rows at its
default size in any case: when the composer needs more room than is left, it scrolls from the
bottom, so the field stays in view. The host is told the grid the terminal's surface shows.

A selection in either raw view takes the session's own selection colours, except on iOS, which
draws its own highlight over a page's selection. On the desktop a copy gives the selected pieces as
lines laid out by their cells.

## The boundary

The window is a WebView and the WebView is not trusted. Section 13 of the specification fixes what
that means, and each rule is a fact about a file here rather than a convention:

- **The interface is bundled.** `tauri.conf.json` names `../dist`. Nothing loads application code
  from a service.
- **Only named commands.** `src/commands.rs` holds the whole surface as a table. Each command names
  one protocol method in its own body; the page supplies parameters and never a method, a path or a
  command line. An operation with no command cannot be reached from the page.
- **Parameters are parsed, not forwarded.** A command turns the page's JSON into the method's own
  Rust type before anything is sent. The canonical encoding is KR-CBOR-1, where an identifier is a
  byte string and a counter an integer; forwarding the page's JSON would put text on the wire where
  the host expects bytes.
- **A restrictive policy.** No remote scripts, no `unsafe-eval`, nothing framed or embedded, images
  only from the bundle or from bytes this application produced.
- **Markdown is rendered, not injected.** `src/markdown/render.tsx` turns an established parser's
  tokens into elements. It never produces an HTML string, so there is no markup to strip. Raw HTML
  in the source renders as the text it is.
- **Links are checked and opened by the backend.** `https` and `mailto`, and nothing else. A link
  in agent text is a button that asks the backend; the page never navigates, and it is granted no
  opener command of its own.
- **The window stays on the bundle.** The main window is built from its configuration with a
  navigation handler that refuses any top-level navigation away from the bundled interface, and on
  a desktop a handler that refuses new windows.
- **Signing in happens in the system browser.** The account commands take nothing from the page.
  The backend builds the authorisation request, hands it to the default browser (a loopback
  listener on `127.0.0.1:8765` takes the answer) or, on a phone, to the platform's browser-backed
  session, checks the answer and keeps the tokens in the device's secure store. The page is told
  where the device stands and never sees an address, a code or a token.
- **A remote image is imported only when asked for.** A remote image is a placeholder with its URL
  and an import action, and the import is one request, over `https`, with a declared size limit.
- **Exports are written where a dialog put them.** The page asks for a destination, the platform's
  own save dialog answers, and the backend remembers that answer for exactly one write. A path the
  page names is refused.
- **Pairing's secrets stay native.** The page types a code, or asks for the pasteboard, the
  scanner or a picture to be read, and is shown views: an invitation's service and proposed rights in words, an attempt's state, the
  grouped value both devices show, and a confirmation's description. It is never sent an
  invitation's text or secret, a key, a transcript, a challenge or a proof, and it cannot complete
  a confirmation: `owner.confirmation.complete` is a method only native code calls.
- **A hand-over's plan stays native.** The page holds a reference and nothing else.
  `owner.confirmation.request` and `grant.transfer` are methods only native code calls, and the
  transfer only after an owner device has answered.
- **Recovery's secrets stay native.** The page asks for recovery to be turned on and for the kit to
  be saved. The seed, the bundle's locator and the account's token stay in native code, and the kit
  is written to a destination the save dialog returned. `src-tauri/tests/recovery.rs` holds this
  one.

- **A copy that left is deleted by the person's answer.** The page lists what has left the host and
  names a copy by the reference it is listed under. `retained_delete_ask` raises a dialog of this
  application's own and returns a token only on a yes, `retained_delete_finish` takes the token
  once, reads the list again and asks for the deletion, and `retained_delete_cancel` drops it. The
  token is bound to the reference and, for a copy the host lists, to the host's environment and its
  privacy generation, and it runs out after two minutes. `privacy.retained.delete` is a method only
  native code calls, and only for the host on this computer. A native dialog is the owner's
  confirmation at this computer and no proof that a person is present. The dialog has three buttons,
  "Don't delete", "Delete" and "Cancel", so the button that Return answers and the one that Escape
  answers do not delete. `src-tauri/tests/retained_delete.rs` holds the rest of this one, and a case
  in `src-tauri/src/retained.rs` the order of the buttons.

`src-tauri/tests/boundary.rs` reads those files and holds them to those sentences.

One hardening switch is deliberately off. `freezePrototype` freezes `Object.prototype` before the
page runs, and the terminal library assigns `toString` to one of its own namespace objects while it
is being evaluated; against a frozen inherited property that assignment throws and the window comes
up empty. The setting is written into `tauri.conf.json` as `false` rather than left out, so the
choice is visible where the rest of the boundary is.

## Pairing with a host

"Pair with a host" is where this computer becomes one of a host's devices, and it runs in native
code, in `src-tauri/src/device`. The page asks for a code, or for an invitation to be read from the
pasteboard, the camera or a picture, and native code does the rest with `kr-client`'s pairing
module:

- This computer's keys are in the platform's secret store, the Keychain, the Credential Manager or
  the Secret Service, under "KalaReach Companion". The name it offers a host is its host name.
- A code's tries are counted in `pairing-budget` in the application's data directory, under a key
  kept in the same store, so a restart, a reboot or a second copy of the application spends from
  the same five.
- The hosts it is paired with, and an attempt still waiting for its owner, are records in
  `pairing`, each written whole and renamed into place. They hold no secret.
- The service it pairs through is `https://reach.kala.to` until the person picks another, and the
  choice is kept in `pairing-origin`.
- The host its commands go to, and the pairings that the last decision of the application saw, are
  kept in `command-host`, written whole and renamed into place. The file is one JSON object with
  three members, each required: `version` (1),
  `in_use` (a digest or null) and `seen` (a sorted list of digests). A pairing is one SHA-256
  digest over a label of the file and the host's identity, the host's endpoint and the identity
  the host gave the device, so no endpoint key stands in the file in the clear, which the phone's
  backup carries. A file that is absent means no host in use, with every listed pairing seen. A
  file that cannot be read, or that is not exactly this shape, is an error with words, and a
  choice by hand mends it. A bare host identity written by an earlier build is migrated when the
  application opens; a device that could not write the migrated file refuses to start a pairing
  until it can.
- Which computer a paired phone talks to is decided in one place, from these records: the list of
  paired computers, `command-host` and the attempt that may still wait. The decision runs when a
  pairing ends and when the application starts, and it never takes a pairing that the person
  left, that is still being made or that the person stopped. After every decision, choice and
  forget, and after a stop's step that sees the pairings, one step reads `command-host` and the
  list of computers together under one lock. A stop whose owner ends first makes no such step.
  What that step reads is what the application remembers of the host in use. A file or list that
  cannot be read leaves the choice not known, which is not none. When a read or a write fails, the
  connection's state says in one plain sentence that the decision could not choose a computer and
  tries again by itself, at the pace of the keeper's own retries. Where the decision read the saved
  choice as damaged and the step read the choice as not known, it says instead that the saved
  choice is damaged and to pick a computer by hand. Neither sentence names a host, a path or a
  system number; those go to the log. A sentence is shown only while no connection is held and no
  choice or keeper has words of its own. Every end of a choice, every forget that goes through, a
  choice by hand that goes through and a step that reads the choice otherwise than before takes it
  away.
- The last release matrix this computer accepted from the managed service is kept in
  `release-matrix`, and it is read again at start, when a pairing attempt starts, when the
  application comes to the front and when the phone unlocks, whenever the kept copy is six hours old
  or older.
- A phone that iOS started before its first unlock cannot open its records. The commands say the
  device is locked, and the records open at the unlock, or when the application comes to the front,
  without another start.
- On iOS the `pairing`, `pairing-budget`, `recovery` and `release-matrix` directories are kept out
  of the device's backup. The keys of the first three stay on this phone, so a restore onto another
  phone leaves no records there, and the person pairs again; the matrix copy is read again.
- On Android no system backup or phone transfer carries anything the app keeps: a new or restored
  phone starts empty and pairs again. Kept answers stay behind; drafts return only through sync,
  settings through sync or the recovery bundle.

## Where a phone's commands go

A phone has no host of its own. It pairs with one, and from then on the commands the page calls are
asked of a host it is paired with, over the connection this device is authorised for, with the
rights its grant carries and no more (`src-tauri/src/hosts.rs`). The first host a phone pairs with
becomes the one in use, and the Hosts screen lists every host it is paired with, each with "Use this
host"; a computer that reaches a host of its own keeps that one until a host is chosen. The choice
is remembered across runs and taken up again when the application starts.

The application says what is true at each moment, as `connection_state` and the `kr://connection`
event: connected, with the rights, or not connected, with why. Each change gets the next revision, and the page applies every revision once, in order. When it has missed changes, it asks `connection_since` for them. When it is further behind than the application keeps, it takes the whole current state as a new base. While the window is visible it looks again every few seconds, so it also finds a last change that was lost. A connection that ends is taken up
again after a pause that grows while the host does not answer, a host that accepts a connection and
then closes it is waited for as one that does not answer, and a command made while there is no
connection is refused as such. The host on a computer's own machine is reached in the same way,
whether it was not there when the application started or its connection ended. Each choice of host
has a number, and a task that keeps the connection of an earlier choice can neither install its
connection nor record its loss once a later one is made. The Sessions and Hosts screens read their lists again each time the connection
comes or goes, and show nothing of a host that is not the one reached. The inbox is one list across every host the phone is paired with. The host in use is read by the page; each other host is visited by native code (`src-tauri/src/inbox.rs`, the command `inbox_hosts`), over a connection of its own that the next visit reuses while it answers and that is let go when the host is forgotten or taken into use, while the Attention tab is shown and not otherwise. A visit reuses the connection of a member's device without presenting the device's lease again until the lease the host holds is due to be replaced, or the host refuses a read as not permitted (which may be that lease having ended), because the host keeps a row for each presentation; and a connection belongs to the account that was signed in when it was opened, so one whose account has signed out or been replaced has ended with it and is replaced by a new one, or refused in words when no account is signed in; and the answer waits for the slowest host. A host whose inbox was read for an account that has since signed out or been replaced is listed with no read, and `others` says that it refused, in the account's words; if a newer visit keeps reading for the account that left, so that the pass cannot retire that read in its three rounds, the row is still listed with no read, and `others` keeps what that visit found of the host until the next pass. Each visit is bounded to ten seconds, so a host that takes the connection and answers nothing holds up no other host. A visit is made through the device's one endpoint like any other connection, so it never closes or refuses the connection of the host in use, whatever relays the two hosts share. A visit finds the host's whole inbox and the numbers of its sessions, that the host answered and refused, with the request of the visit it refused (the connection, who the host is, the opening of its session, or the inbox) and the refusal it sent, that this device could not give a member's host the lease it needs, in words of its own, or that the phone is out of contact with it and since when. The owner of the connection's state keeps what each visit found and tells it when the visit ends, in order with every other change: `inbox_hosts` answers with each host's last whole inbox and the owner's revision when the pass read its rows, and `others` of `connection_state` says how contact with each host stands, with the refusal or the time of the loss. Rows are tagged with the name of their host once a second host holds rows or a visit outcome, so a host paired a moment ago adds no name until its first visit commits; a tap on a row of another host takes that host into use before it opens the session, and the tab's count is the rows waiting for the person on every host. A host that does not answer, the host in use included, is drawn as a row of its own, "out of contact", with the time since this device last heard it and the words that its sessions may still be running. It is never counted among the failures, and the rows last read from the host stay below it, said to be from that read. A host that answers and refuses a visit is another row, "refused", under every filter, whose title says what was refused ("refused to say who it is", "refused to open a session for this device", "refused to show its inbox", or "did not take this device's connection" when the connection was refused before any request), in the host's words and with what to do about them, or, for a member's host that this device could not give the lease its organisation signs for it (signed out, the account not a member, the organisation's service not answering, or another account signed in since the connection was made), in the device's own words: it is in contact, so no loss of contact is noted or counted for it, and nothing it held before is listed. The host in use is not visited. If the host refuses a request or the handshake, answers the opening of a session that the connection has ended, or has no room for another connection, or this computer has no connection left to give, or this device cannot give a member's host the lease it needs, it reads as refused, with the reason in words, and it stays in contact, so no loss of contact is noted for it; so does a connection that this device ended because the account signed out or another signed in. The words are the host's own for a request it refused and for a paired host's refused handshake, and the application's otherwise, the host on this computer's own machine included. A hello that the host on this computer's own machine answers with something other than an acknowledgement, or with a version this build does not take, is one such refusal, in the application's words; an answer this build cannot decode reads as out of contact. If its connection ends for another reason, cannot be opened, or is refused at its admission for another reason (for example an authority withdrawn since the handshake), it is out of contact. A host that revoked this phone, or whose grant for it ended, sends no refusal the transport counts as one (it answers as it does an unknown device, or closes the connection), so it is drawn as out of contact. Nothing is written to disk, and a host the phone forgets or begins to use is no longer visited, and is not reported by a pass that was under way when it was: the pass answers from what the owner holds once all the visits have ended; it holds no record of a forgotten host, and it leaves the host in use, whose record it does hold, out of the answer. The page keeps the last read of each host as a cache that carries the epoch it was read under and its place in the order of reads. A read of another epoch replaces the cache whatever its place; a read of the same epoch replaces it only when it is later. The cache is shown only while the connection's state gives the host that same epoch, and it is dropped when the state names the host neither as in use nor among the others, so a host forgotten since the visit shows neither rows, nor a contact row, nor a refusal; a host taken into use since the visit shows none of them as another host; and a host paired again starts with none. The page reads the host in use itself and keeps what it read under the key the application answered with: the host, its epoch and the connection's number. It keeps a read only when that key is still the connection's latest when the read ends, and shows it while the host and its epoch hold, so a reconnection keeps the rows and a refusal or a replacement hides them. A read that is dropped makes one new read at once, and a second one waits for the next round. Every row of contact, for the host in use and for the others, is drawn from the connection's latest state, and a loss reaches its next level at the instant the state gives, or at once when the state arrives after that instant. The desktop's Attention screen draws one such row, for the host in use only, under the "Everything" and "Out of contact" filters and no other, titled "This computer is out of contact" for the host on this computer and "<name> is out of contact" for a paired host. A connection the host withdrew is
replaced by one it admits, `connection_state` counts each replacement in `replaced`, and the window
says so once for each. Nothing is sent again for the person.

Limits of the inbox. For another host the loss starts at the first failed visit, and visits run only while the Attention tab is shown. The replay is memory only and keeps 256 revisions: a page further behind takes the whole current state once, and a refusal that came and went during a long suspension is not replayed one by one. A failed emit is found by the page's tail within one interval, not at once. A host that is not in use and is replaced at its endpoint by another host identity loses its row, its cache and its connection at the next pass, not at once; the pass leaves the host in use out of that reconciliation. A re-pair that completes between a visit's second check and its commit can commit one read over the old pairing; the next visit replaces the record. A forget of any host makes stale each visit of that pass that has taken its fence and is not yet admitted, which costs the other hosts one pass; a visit that starts after the forget takes the new fence. Where the pass cannot retire a stale read in its three rounds, the page keeps its older cache of that host until the next pass. A refusal this device makes itself (its own budget, an account that signed out before the dial) ends a loss, so one real loss can become two records, each with its own start. The owner is memory only: nothing survives a restart. A rename of the host in use is not followed. The host on this computer has no row while another host is in use. The pairing screen's contact can differ from the connection's for an owner host. Not built: any notice, push or desktop alert; finding a loss while the phone is closed; acknowledgement.

When a session screen loads on the phone, it opens that session before it asks anything about it: it picks a token and passes it, with the session and the share if it holds one, to `session_open`. The host opens the session on a connection of its own, under that grant, and says what the grant allows. Every command about the session carries the token. A token can be used once, and a command that names an opening another has replaced executes nowhere. The connection kept for the host alone serves the host's own reads, and the host refuses it every command that would reach a worker.

A member host's links and views belong to the account too: when it signs out or another signs in, they end, and a new one is opened only under the account signed in then, and only while the keeper of that sign-in holds a lease the host took; until it does, a link ends in the words of the stop the keeper holds against the service, and when it holds none (after a start, a sign-in or a switch, or once a held stop's time has run out), in words that say the device is still presenting its lease. Each opened link is watched. If its connection is lost and the grant has not ended, the application reaches the host again as the same opening, after a pause that grows, and the page is told `reconnecting` and then `open`. If the share ends, the page is told `ended` with the reason, and no connection under another grant takes the link's place. If the host cannot be reached when a screen opens, the opening stands as `reconnecting` and the application keeps trying. A command made outside any screen, such as the inbox's or a kept answer's, goes over one of at most four links that the application opens under the pairing and lets go when they are idle. At most eight sessions are open at once, and leaving a screen closes its link once the mutations in flight on it have answered.

A raw terminal view of a paired host's session has a connection of its own, which the host opens for the session under the grant the screen runs under. The view belongs to its opening and ends with it. When only the view's connection is lost, the application asks the host again, on the opening's live link, what the opening allows, and the page opens a view again. The last screen the view drew stays, and nothing the person typed is sent again.

`src-tauri/tests/phone_sessions.rs` runs these paths against kr-controller's in-process host with a real session worker behind it, a second paired device holding a share, and a link whose connections a test can hold, refuse or drop.

The pictures a session was sent are listed by the host and read by the phone when the person asks. The conversation pane has one control, "Pictures in this session". Opening it reads the first page and "Read again" reads the first page once more. Nothing asks the host for the list before the person has opened it; while it stays open, a new connection or opening reads it again, also while another pane of the screen is in front. One command, `session_images` (`src-tauri/src/session_images.rs`), reads a page on the link of the opening the screen names, so the host decides it under the grant that opening acts under. It answers `served` with the host's page, or `not_served` for a host of a release that does not list the pictures, which the screen says in words ("Update the host"). A device that is not paired with a host is refused before anything is sent.

The page draws a thumbnail only after its own check. The handle must name the environment of the host the phone is connected to and the session that was listed. The host must have presented the file as an image. The thumbnail must be the unpadded base64url text of a PNG of at most 48 KiB whose header chunk is 13 bytes long and named `IHDR`, gives a width and a height between 1 and 512, and gives the width and height the preview claims. The file must also be whole: every chunk is complete and its CRC-32 holds, there is an `IDAT` chunk, and an empty `IEND` chunk ends the file exactly, with nothing after it. A CRC-32 shows that a chunk is complete and unchanged since its checksum was written; it does not show who wrote it. The page leaves the rest to the platform: the header's other fields (bit depth, colour type, compression, filter and interlace), the chunks between the header and the image data, the inflated size, the filter bytes and the zlib stream. A picture the platform reports it cannot decode becomes a chip as well, and stays a chip when the list is read again and the host gives that file the same thumbnail, since it is the same picture. The page draws it again when the host gives the file another thumbnail, and after a new connection or opening, a refusal or a host that does not list the pictures, each of which empties the set. A damaged stream that the platform accepts can stay a picture. Any other file is shown as its name, a chip, and the chip says why: not from this session, not an image, no preview, not a PNG, too large, size differs from its claim, or could not be shown. The phone holds at most 64 entries, chips included, and at most 3 MiB of thumbnail bytes, newest first, and asks for no page once it holds them; a note then says that only the newest are shown. Every request carries the connection, the opening and the attempt it was made under, and a reply, page or failure, changes nothing unless all three are still current. The attempt rises at each new first page, each refusal, each clear and each replacement of the held set, so a late page of an earlier list cannot refill what a newer one removed, and the cursor of an older attempt is dropped. The first page of a new list replaces the held set. The set is cleared at each change of the connection or the opening, when the session ends and when the host refuses the list, and nothing of it is written to disk.

`src-tauri/tests/phone_images.rs` sends a real picture to kr-controller's in-process host, binds it to a draft, prompts with it and reads the list through the invoke path: the picture is absent until the prompt, and then it is listed with the thumbnail the host made.

Voice on a phone starts with a question: a host that holds no voice grant for the device refuses a
preparation, and the voice screen shows the host's words, every action the default grant permits
in the sentence the protocol states it in, and the sessions to choose. Allowing sends the sessions
and the default actions to the host as this device's own grant, which native code names, so the
page never holds the identity the host gave the device. The answer states what the grant permits
and any action the device's own access does not include, which the person reads before the call
is shown. When replacing the allowance ended a call whose close could still reach a worker, the
host's answer names the workers that have not yet confirmed the fence, and the screen names the
sessions still to confirm, and says when the answer left workers out, before the person goes on. A
call that ends says the same, and says when the host's answer gave no status for its workers that
the app could read. The allowance stays until the person changes it.

An invitation on the pasteboard, in the code a phone's scanner sees, or in a picture the person
chooses, is read by native code, not by the page. Only a phone has the scanner and the picker: the
pairing view says which sources the device has, and a computer offers the pasteboard alone. The
scanner is a full-screen camera view (CameraX on Android, `AVCaptureSession` on iOS) and the picker
is the system's own. Both decode with the platform's detector, Vision on iOS and ZXing on Android,
and the text of a code goes from the platform's half to Rust and no further. Printing a reading
shows its kind and never its text. The Android scanner's window is secure, so a screenshot does not
show what the camera sees. iOS has no way to keep a screenshot from being taken, so the iOS scanner
hides its preview when the application leaves the active state and while the screen is recorded or
shared, and cannot stop a screenshot. A screenshot taken while the scanner shows a direct
invitation's code can hold that code; the invitation is short-lived and is spent by one pairing,
and it does not pair a device by itself, since the host's owner approves the device against the
value both screens show. The page is told that an invitation was found, never what it says.

One intake runs at a time, and a new one ends the one before it. An invitation a phone read is
dropped when the application goes to the background (on Android, when it pauses), and so is a
picture still being read; a code the scanner or the picker decoded is handed over only by an
application that has been in front since it began, so one that left while the scanner was closing
gives the code to nobody. Taking the application out of the active state for the Control Center,
the Notification Center or a question the system asks, such as the one about pasting, drops
nothing. A scanner or a picker the system does not show within ten seconds ends the request. The
camera's failures have words of their own: the camera is not allowed, with a button that opens only
this application's page in the system's settings, the picture shows no code, and the camera or the
picture could not be opened. A phone keeps its screen on while the value to compare with the host's
shows.

A code invitation that names a service other than this computer's raises the system's own alert,
modal to the companion's window, before anything connects there. The alert names both services, and
declining it connects nowhere. Each change reaches the page as a view on the `kr://pairing` event.
The page reads each view, and the connection's state for the indicator in its top bar, only once its
listener is registered, and keeps a change it heard over a read that answers later.

`src-tauri/tests/paired_host.rs` pairs a phone with kr-controller's in-process host and then reads
through the paired connection: the host chosen first, the commands the grant allows and refuses,
a host lost and reached again, a host remembered across a restart, two hosts chosen between, one at
a time and two at once, and a choice that could not be kept.

`src-tauri/tests/pairing.rs` pairs this computer both ways against kr-controller's in-process host,
confirms one request as its owner and declines another. It calls the pairing commands the way the
page does, through the invoke path on Tauri's mock runtime, and keeps every answer and every
payload of the two events the application publishes. None of them carries an invitation's text or
secret, the code's secret characters, a challenge's identifier, nonce or digest, the owner's proof,
the transcript and bundle digests the owner approves, or a key of this computer, the owner or the
host, and a secret planted in one event is found by the same scan. It shows the page told when the ceremony a phone offers changes. The same suite runs the watcher
against two hosts that share a relay and against a host that answers nothing, and reads a code for
another service through a stub alert that declines and then accepts it. It reads a code through a
scripted scanner and picker behind the same seam, and shows that a reading never prints the
invitation's text, that an intake overtaken while it waited holds nothing, and that what a phone
read is dropped when the application stops being in front.

`scripts/e2e-pairing-device.sh` pairs a phone with a real host through the installed application's
own screens, on the iOS Simulator and on the Android emulator. The host is kr-controller's daemon
on the loopback interface, and it holds one session. The run shows a changed secret locking nothing,
the value the phone shows equal to the host's, the phone paired once the host approves it, and the
alert a code for another service raises, with Cancel contacting nothing and accepting contacting
that service once. On the emulator it also shows the scanner kept out of screenshots and fitted to
the largest text size, and the attachment picker on a phone whose camera the system has refused for
good: a paired phone is offered files only while it is in contact with its host and holds the
rights to upload a file and to send a prompt; where it is offered none, every source is disabled and
the screen says nothing of the camera. It then shows the paired phone as an owner device: the host asks
it to confirm one of its own requests and, separately, a second device it would add. A cancelled
prompt confirms nothing and leaves the request listed and the invitation behind it refused. On the
simulator the alert is cancelled once, and the system's Face ID is then sent a face that does not
match and cancelled at the system's sheet once it says the face was not recognised, so that Face ID
is shown to run and a refusal there to leave the request unanswered; on the emulator the system's prompt for the screen lock is cancelled.
The same request is then confirmed, with a matching face on the simulator and the PIN of the
emulator's screen lock, and the host spends that confirmation on the invitation. On the emulator the
PIN is taken away while the second device's request is listed: the button that confirms goes while
the request and its value stay, and the button returns when the PIN is set again. On the simulator the run
also pastes an invitation another application copied, answers the system's question about
pasting, and presses "Pair" on the invitation that is still held. The run then
searches the phone's log for the invitation's text and secret, and for the text and code of the
code QR; a log that could not be read, or that shows nothing of the application, fails that check
and is never counted as clean. It also checks the development package: the network security
configuration the verifier's library merges in keeps cleartext off, and the development build
names its own configuration so its development server, which speaks plain HTTP, stays in reach.
With `KR_PAIRING_LEG=images` the same script runs one more leg, on the iOS Simulator only. The
host's first session has been sent five files: the phone draws the one whose thumbnail it can verify
as a picture named by its file, and shows each of the other four as a chip of its file's name and the
reason, because their thumbnails are not a picture, give another size in the header than the host
claims, are over 48 KiB, or are cut short in their image data. A link in the agent's message opens
the browser only when it is tapped: the run counts the connections the link's service has taken
before the list is drawn and again just before the tap, with the application in front and the
browser not. It then reads what the host lists for the session beside what the phone shows.

`scripts/e2e-android-release.sh` shows that the minified Android release build checks who it is
talking to, and that it can reach the deployed service. The build is signed with the debug key,
checked as a package (`scripts/lib/android-network-config.py`), installed on the emulator and driven
through its pairing screen. The check follows the manifest's name for its network security
configuration to the file the package holds under it and reads what the configuration permits: cleartext
traffic is off by default, it is permitted to the revocation-list hosts of the authorities the
deployed service's certificates come from (`c.pki.goog`, `e5.c.lencr.org` and `crls.ssl.com`, by
their exact names), and it is permitted to no host of this project nor any parent domain of one. It
first runs against configurations that must fail (one the manifest does not name, a disabled entry,
a parent where an exact host is needed, a broad exception, a permissive default), built from the real
output of the build tools, and stops if any answers wrongly. A local TLS server whose certificate a
private authority issued records what the phone does: it connects and ends the handshake after the
server's hello, as a TLS alert or as a closed connection (the two are recorded apart), and sends no
request, since the emulator trusts no such authority. That control is a refusal of an issuer, not of
a name that does not match, and it cannot tell a build that kept the platform verifier from one that
lost it. What tells them apart is a public origin whose certificate the system trusts and which
offers no pairing (`KR_RELEASE_PUBLIC_ORIGIN=https://example.com`): with the verifier the screen says
that the origin offers no pairing, and without the retention rule of `proguard-rules.pro` it says that
the service could not be reached. `--without-keep-rule` builds that second package and puts the rule
back. The run also makes one attempt, with a code no host holds, at the deployed service, whose room
admits a socket for any locator and reserves nothing for an unknown one: it ends with the words for a
code no host answered, and a build whose verifier cannot check the service's certificate ends with the
words for a service that could not be reached. A release build with no network security configuration
for the revocation-list fetch is that build: Android's revocation check needs a list over plain HTTP,
and the certificates Cloudflare serves for the deployed service name nothing else. The attempt is
sent only once the pairing screen names the deployed service as the one codes go through.

## Notifications on a phone

Each paired host has a row under its name on the Hosts screen that says where its notifications
stand and offers the one thing the person can do about it. Off, it says so and offers "Turn on
notifications". While the steps run, the words name the step, announced politely as a status and
never as an alert, since nothing is wrong. On, it says so and offers nothing: the system's setting
stops notifications on this phone, and only the host ends a destination. A stop says what happened
and offers "Try again", and "Open settings" when the system's setting is what the person has to
change. A computer has no notifications to turn on and the row does not appear.

Below those words, once the person has asked for notifications, a switch named "Previews" chooses
what a notification shows: what needs the person (on, which is the default), or only that something
does. The switch reads as changed at once and waits while a step runs. Turning it off takes the host's
key out of what the phone's receivers hold before the host is told, so a preview already on its way is
not opened; turning it on files the key first. A receiver that is deciding at that moment is ordered
against the change. On Android, the change of the keys waits until every receiver that is deciding has
posted what it decided, and a receiver that starts later reads the keys as the person left them; the
wait is on a thread of the plugin's own, since the command arrives on the main thread. On iOS, the
extension is another process and shares no lock with the application, so it reads the host's key again
after it opens the preview and shows the preview only if that key is still there. The time between that
read and the hand-over to the system is a few operations and does not grow with the time the open
takes; a notification that passed the read before the key was removed was decided while previews were
on. The host is then told with `device.push.register`,
which carries the choice: a host seals nothing and names no recipient key in later notifications when
it is off. Only that registration is repeated, under the authorisation identifier the phone already
keeps and with no new token proposal. A host that cannot be told leaves the row needing the person,
the choice stays recorded, and "Try again" runs the whole sequence with it. A choice that the record
cannot keep, or whose key cannot be filed for the receivers, is not made: the switch goes back and the
person is told, so that off is never off in name only. Choices are made one after another, so one
that is let go never undoes a choice made after it began. The choice a run tells the host is the one
recorded when the run begins to tell it, before the keys are filed, so the host is told off after the
receivers were asked to let the key go, whether or not they did; a choice made after that is told by
the run when it goes round again. The receivers are given ten seconds to answer a filing of the keys. The native call itself is sent in the
turn of the caller that asks, so that calls reach the platform in the order they were asked, and then
runs to its end on a task of its own, since Tauri's callback for a native answer panics when the
caller has gone; a late answer is discarded. One that does not answer in time is a filing that failed, and it
leaves what the receivers hold unknown: the next filing is made even for a
set they held before, the rows say that the keys were not filed in time, and a choice that asked for
the filing is let go. A filing that fails does not stop a run or start one:
the host is still registered, the rows of hosts that are on say that the receivers could not be handed
the keys until a filing succeeds, and each look files them again, alone, without the gateway or the
host. "Try again" on such a row does the same and starts no sequence, since a sequence would spend the
gateway's issues and retire the credential the host holds without changing what the store refuses.
A host that refuses a change of previews, or whose answer is lost, after the gateway has issued for it
may be left with a credential the gateway no longer takes, and the row says that it may not be able to
notify this phone until it takes a registration. A host that took the registration and then refused
the preview key, or whose answer to the key was lost, is said to hold this phone as a destination and
not to have confirmed its key.

A registration whose outcome nobody knows is kept as that and is not replaced by the phone of its
own accord. That is a registration whose answer was lost (the connection ended after it was sent,
or the host did not answer within a minute), one the host answered as an outcome it could not
establish or in a way the phone cannot read, and one sent when the application ended. The row says
so, with the earlier result in the words ("The host may or may not have taken this phone as a
destination: ..."), offers "Register again" in place of "Try again", and names the registration it
shows when the person presses it. While the registration is kept, a later stop of a look (for example, the host
could not be reached to ask) is shown beside those words, not in
place of them. A look when the application comes to the front makes no other
registration, and neither does the minute that lets a refusal be tried again. While the
application runs, each asks the host about that action over a connection of its own, at most once a
minute, and the registration is settled when the host says what became of it. The host is asked by sending the exact request again, which it answers from its record of the
action and never acts on twice; that request holds the credential the gateway issued, so the phone
keeps it in memory only, while the outcome is unknown, and drops it when the host's answer settles
it, when another registration of that host is sent, when the host is forgotten or the account is
deleted, and when the application ends. A late answer to an earlier registration drops nothing that
is held for a later one. If the host took it, the host is on, the choice of previews it carried is
the one the host was told, and the preview key is told; if its receipt says it refused it or never
admitted it, the row says so and the next look registers again, as it does for any refusal. Any
other answer leaves the registration unknown, and the row says what the host answered. A refusal in
answer to the repeat does not settle it, since a host that no longer admits this phone refuses a
repeat for that reason too, so the person decides; neither does an answer the phone cannot read as
the registration's result, or a receipt for another action, and the request stays in memory to be
sent again. After a restart none is held, and a host answers `action.read` for an action it routed
to itself and not to a session by asking for the same request again, so a look asks nothing: the row
says that the application ended and that only the person can decide. The person's request asks about
the earlier registration once more before it registers again (after a restart by `action.read`), and
registers again, under a new action, unless the host says it took the earlier one: a read that is
undecided, or that says the host refused it, is followed by the new registration in the same run.
A request that names another registration than the one the host stands at, or none, is for a
view the host has left, and sends nothing; the name is compared where the host is claimed, in one
hold, so a registration that a run sent after the view was read is not replaced by a request made
for that view. A refusal by the host, a refusal for now, and a
registration that was never sent (the phone could not reach the host, or could not keep its record
first) are not unknown, and are retried as before.

The page asks five commands of the backend: `push_view`, `push_enable` (with, once a registration
has no known outcome, the action of that registration), `push_previews`, `push_refresh` and
`notification_route`, and is told of a change on the `kr://push` event. Every view
the backend hands the page carries a revision, counted in the order the views are read. The page keeps
the view with the highest revision it has seen, whether it came on the event or as the answer to a
command, and drops an older one: an answer read before a change can arrive after it. `push.rs`
sequences the steps for the host the person chose and holds the result in `push/push.json` under the
data directory: per host, whether the person asked, the authorisation identifier this phone issued for
it (so that asking again issues under the same one), the digest of the token the registration that
last turned the host on proposed, the choice of previews and the choice the host was last told (a
record from before the choice existed reads as on), and the last outcome in words. For a host whose
registration has no known outcome the entry has one more field, `unsettled`, an object of five
members: `action_id`, the action the registration was sent under; `words`, why it is not settled;
`digest`, the digest of the token it proposed; `previews`, the choice of previews it carried; and
`at_ms`, the time it was sent. It is written before the registration is sent, so that the
application ending cannot lose that one was; it is cleared when the host's answer settles it (the
host took it, or refused it) or `action.read` says which, and when the account the registration was
made under is deleted, since the service may have removed it with the rest and the person's next
request then runs the whole sequence. When the person asks for another, the gateway's new issue
replaces the credential the earlier one was sent with, so the new registration's own entry takes
its place before it is sent, and when that entry cannot be written the earlier one is dropped, not
put back: the registration is made again as one that was never sent. A host with none has no such field in its
entry, a record without it reads as none, and a release that does not keep it reads the record and
ignores it. The file holds no token, no key and no credential. A file that cannot be read, damaged or
written by a build this one does not know, is moved aside as `push/push.unreadable-<time>.json`
and never written over, and the failure is logged. The new record marks each host paired at that
moment as lost: the page shows it as needing the person, in place of off, across restarts, until the
person turns that host on again, which issues a new authorisation identifier (the old one stays in
the file set aside), and a look leaves it alone. A start that finds a record set aside and no
record, because the start before it ended in between, marks the hosts then. A file the system fails
to read, one that cannot be moved aside, and a list of paired hosts that cannot be read leave the
record where it is: nothing is written and no host is started until a start can deal with it, and
the page says to close the application and open it again for each host that was paired then. A list
of paired hosts that cannot be read marks none: once it can be read, a host the record never heard of
shows as needing the person, in the same words, and none is started until the application is opened
again. A start drops what the record kept of a host this phone is no longer paired with, once the
list has been read. A record that cannot be moved aside is tried under at most a thousand names and
then left where it is. `docs/delivery/README.md` ("What the phone does first") says what
the steps are. A run changes a member's host only under the account its connection was opened under:
when that account has signed out or been replaced, the run stops before its next change, in words that
say so. A run the person starts and a run a look starts reach their host alike, through the device's one
endpoint: neither holds anything, and neither takes a relay from another host or waits for one. A run a
look starts is a visit: its connection is not opened again when it ends, and the host's refusal is
reported as the host's own. The application looks again with `push_refresh` when it starts and each time it
comes to the front, on whichever screen, because a person who left to change the system's setting
comes back to the screen they left. A look that cannot read the notification token cannot say that a
host which is on still has the token it was registered with, so it shows each such host as needing
the person, in words that say the phone will check again the next time the application is opened,
and starts no run; the next look that reads a token shows the host on again, or registers it when
the token is another. A run the system ended with the application is retried by the first look when
it was last heard of a minute or more before the start, and waits out the rest of the minute
otherwise; one that had sent its registration, or was about to, is not retried: it is a
registration whose outcome is not known, and the first look asks nothing about it. A tap on a notification opens the application, and
`notification_route` hands the page the screen once; the page goes to the attention screen, where
what needs the person is.

The platform plugin carries the commands the steps need to native code: the permission, the token,
the record of the registration being waited for, the set of preview keys the receivers hold, and the
route of a tap. The set is built from the record and the paired hosts under one hold, whole each time
(this phone's preview seed, and the preview key of each paired host whose record is not lost and whose
previews are on), and handed over before the host is reached, when a host is forgotten, when the
choice changes and at each look; the receivers' store is made equal to it, and a list of paired hosts
that cannot be read hands over nothing. Its
Android half is `PlatformPlugin.kt` and the receiver in `native/android`; its iOS half forwards to
the application target through an adapter found by name (`KRPushAdapter`), as the voice call does.
On Android, each read of the token asks Firebase for its current token as well, and waits for
the answer for at most two seconds: a token that differs from the stored one is stored, and when
Firebase does not answer in time, or the build has no Firebase configuration, the stored token
stands. The receivers answer a registration challenge through one function of the Rust library
(`native/platform/src/push.rs`), reached by JNI on Android and by C symbols on iOS. A debug build
reads the gateway's origin and, when the request holds one, the registration token from
`kr-probe/push-request.json` in the data directory, because a device run may have no provider; a
request with no token leaves the platform's own in use. A release build reads neither.

## Plugin setup

Only the phone that requests setup can confirm it. Setup starts no program.
After a lost reply, the phone checks the receipt. It never repeats setup.
Without proof, the result stays unknown. Availability can change after setup.

It is not possible to perform setup on your phone if the phone cannot detect when the
application goes to background. Going to background ends your visit and prevents your phone from
sending the confirmation that it has already queued, but it does not help to recall a request
that has already arrived at the host.

Before committing a catalogue the host does its final checks, but does not repeat them while the
commit waits. The lack of receipt does not imply that the host did not accept it. If you wish to
try again, you need a new review and to prove your presence once again.

```text
setup_list -> setup_ask -> owner_confirmation_review -> setup_finish
setup_cancel
kept-attempts/<environment>/plugin-setup   CBOR v1   256 records   128 pending   256 KiB
```

## An owner's confirmations

On a computer that is one of a host's owner devices, `src-tauri/src/owner.rs` asks each such host
every two seconds what it wants confirmed. Each visit ends within ten seconds, so a host that takes
the connection and answers nothing is out of contact until the next round and holds up no other
host. A host that is reached, and that this computer cannot give the lease its organisation signs
for it (signed out, not a member, the organisation's service not answering), is in contact, and the
pairing screen says why in the words of what stopped the lease. These visits, like the inbox's, never cut off the host in use. The requests head Attention, and each row has its title,
its description in one line, the time left, and a button named for this computer's ceremony:
"Confirm with Touch ID", "Confirm with your password" on a Mac without Touch ID, or "Confirm with
Windows Hello". A phone names its own: "Confirm with Face ID", "Confirm with Touch ID" or "Confirm
with your passcode" on an iPhone, "Confirm with your fingerprint or face" or "Confirm with your
screen lock" on an Android phone. A computer with no ceremony, Linux among them, shows no button and
says where to confirm instead, and a phone with no passcode or screen lock says that it cannot check
that it is you, and to set a lock or confirm on another device. A phone lists the requests on its
Attention tab, above its invitations, and counts them in the tab's badge. A request whose description does not match what it would authorise says it could
not be checked, and has no button either. A request for a device, an invitation or a hand-over of
control also lists what the grant allows, kind by kind, in a fact named "Allows". The line may say a
role instead ("who may act as the session's controller"), and the fact lists each kind the role
stands for (`docs/pairing/README.md`).

New requests are announced once, on whichever screen is open, in one message for all that arrive
together, with "Review", which opens Attention and moves focus to the first of them. Requests that
arrive while the message is showing join it in place, so whatever has focus in it keeps focus. "Not
now" sets a request aside until it expires, and it stays aside when the person leaves Attention and
comes back. For a device being added, the row shows the value both devices should show, and a screen
reader hears it spelled out one character at a time.

The button sends native code a reference and nothing else. Native code finds the request it listed
under that reference and asks the operating system, which draws the prompt and prints the
request's description in it:
`LAContext` on macOS, and Windows Hello through `UserConsentVerifier` for this window on Windows.
On a phone the platform plugin asks. An iPhone first shows an alert with the request's description
and Cancel and Continue, because Face ID completes when it sees the face and an alert makes the
person choose to go on; Continue starts `LAContext` with the passcode as its fallback. The alert
ends as not confirmed when the application goes to the background. An Android
phone shows the system's biometric prompt: a strong biometric with the screen lock as its fallback
from Android 11, or the screen lock alone when no strong biometric is set up, and before Android 11
a strong biometric alone. A phone with none of these confirms nothing. Which ceremony a phone offers
is asked of the plugin and kept for five seconds, so the person can set a lock in Settings while the
request is listed, and the page is told when the answer changes. Only this watcher gets the phone's
ceremony: revocation and settings sync have none on a phone. One request is confirmed at a time: a
review that starts while the person is being asked about another is refused and asks nothing, and a
phone's plugin answers a second request that reaches it with "not confirmed" and leaves the prompt
that is up alone, because the system's prompt keeps one callback for every prompt of an activity and
a second prompt would take the first one's answer. The prompt is bounded by the
challenge's remaining lifetime, and a ceremony that is never answered ends when that time and a
margin have passed. Only a confirmation inside it signs,
with this computer's key, and completes the challenge; when the time runs out the prompt is
dismissed and the answer is "not confirmed". Nothing on the page can answer the prompt, so a click
that desktop automation synthesises can start a review and cannot finish one. While a review runs,
the watcher does not connect to another host whose configuration shares the reviewed host's relay,
because that connection would close the endpoint the answer goes over.

## Revoking a device on a host you own

Revocation of other devices happens on the hosts that the local computer owns: it can revoke the
devices paired with a host it owns. This happens in native code, in `src-tauri/src/revocation.rs`.
Native code asks each host for a list of devices and, at the same time, reads its authority feed, so
a host that is asleep holds up the list once, even if the local computer owns multiple hosts, and
not once per host. The page just names a host and a device by the references that native code gives
it. It doesn't actually know any keys or identifiers, and it can't send `device.revoke`, as the
table of page commands won't allow that method. Instead, the one command that revokes performs the
revocation in native code.

There are two different ways of sending a revocation to a host, and the host that a request is for
decides which to use. If the host is running on the local computer, it will receive the
`device.revoke` method from native code. It will reply with an acknowledgement containing the state
of its dispatch barrier. Revoking one device leaves this computer's own connection admitted. A
revision of the whole host withdraws it: a change to the rights ceiling, to the organisation or to
the membership leases, a start that finds a fence still owed, a host that catches up with its
authority feed after a restore, or a revocation that names more than one notice can carry. The host
refuses every request on a connection it admitted before such a change, so the revocation is sent
over a connection it admits then. If the host is any other host
that the local computer owns, it will receive the revocation over the authority feed. Native code
signs a request using the local computer's authorisation key and publishes it to the sync service.
The host reads the authority feed when a device connects and then again every 30 seconds. When it
reads the revocation request, it performs the revocation and publishes an acknowledgement to the
authority feed. A paired device can't send `device.revoke` to the host. So the authority feed is the
only way of reaching a host that is not the one on the local computer, whether it is reachable or
not. All revocations require first asking the person through the platform's ceremony. If the
computer does not have a ceremony, no revocations will be performed.

The revocation is completed only once the host's acknowledgement has been read. If the local
computer has published a revocation request to the authority feed and the host has not yet
acknowledged the revocation, the UI shows that the request has been sent, and nothing more. If the
host has acknowledged the revocation but it hasn't been confirmed by all of the session workers, the
UI shows that the revocation has been acknowledged by the host and how many session workers have not
confirmed the revocation. The same is shown if the feed says that the host finished but the host,
answering just now, does not list the device as revoked when it lists its devices. If the host
refuses to perform the revocation, the UI shows that the revocation was refused and the reason.
Acknowledgements are read from the authority feed. The authority feed stores the acknowledgements,
but does not interpret them, so they are the service's word for what the host answered, and not
something this computer can check.

A request published to a feed carries an announcement for the host. Native code seals it from this
computer's stored-envelope key to the host's, and the service places it in the host's mailbox beside
the request. The host reads its mailbox, finds the announcement and reads the feed at once instead
of at its next poll. The announcement says that the feed changed and nothing about what changed. It
expires 55 minutes after it is sealed. The service declines an announcement that expires more than
an hour after the service's own clock and commits the change without it, and it admits a request
signed up to five minutes ahead of that clock, so a longer expiry would let a computer with a fast
clock lose the announcement, and the host would read the feed at its next poll instead of at once.
A request whose announcement cannot be sealed is published without one.

The host announces back. When it acknowledges a request, it places an announcement that the feed
changed in the mailbox of the owner that published the request. It does so for the first
acknowledgement, and again when how much of the revocation the host's sessions have confirmed
changes. The answer itself is read from the feed.

This computer reads its own mailbox at the sync service (`src-tauri/src/mailbox.rs`) each time the
devices screen looks, but only when the screen reads at least one feed, which is when this computer
owns a host other than the one on it. A computer that owns no such host contacts nothing. A service
that asks to be left alone is left alone for as long as it asked, up to an hour. The pass has the
time a feed read has, and taking the lock is part of it. A stop of the mailbox never fails the
screen: the screen says in one line that announcements cannot be read and that answers to
revocations are still read from each feed.

The rules for taking an item are the shared reader's (`kr_client::mailbox_reader`). It opens an item
only against the stored-envelope key of a host this computer is paired with, holds the routing
record outside the box to the fields inside it, and refuses an identifier it has accepted. An item
that opens is written down, and an announcement that a feed changed is counted; nothing else is done
with it. The accepted identifiers are kept in `mailbox/replay.json` in the application's data
directory, each until its item expired and a day more, up to 4,096 of them. At that limit the reader
accepts nothing more, says so, and leaves the items on the service. A pass holds
`mailbox/replay.lock` and does not wait for another window of the application that holds it. A
record of a version this build does not read, or one that cannot be read, is left as found and
nothing is acknowledged.

No answer a host gives says which sync service it reads its revocations from, as the host chooses
which to use with its own `authority.origin` setting. As the local computer doesn't know which sync
service the host is using, it publishes every revocation request at the sync service that it is set
to use. The sync service that the revocations are published to is shown on the screen. If the host
is using a different sync service, it will not see the revocation request and so it will not
acknowledge the revocation. The revocation request will remain in a sent state, so it cannot be
mistaken for a success. If the authority feed says that the host has been removed, the UI shows that
the host is not reachable by authority feed and the request is not published to any sync service. If
the host does not reply at all, the list of devices it previously sent will continue to be shown for
as long as the application is running. The time that the host last sent the list of devices is also
shown. Revocation requests will still be published to the sync service for these hosts.

When this computer sends a revocation, regardless of whether settings sync has started yet, the
revocation is written down before the request leaves. If it cannot be written down, the request is
not sent. Once the revocation has been written down, settings sync stops sending anything until the
device is removed from the shared settings, a step already under way included. From that point on,
nothing written after the revocation is sealed under a key the device holds. Once the device has
been removed, the previously unsent requests are sent, sealed under the key that follows its
removal. This record persists across restarts of this computer. The next step of any companion over
the same data takes the device out of the shared settings. Nothing takes that written-down record
back. Note that the revocation request might have reached the host even if the computer receives no
answer. Therefore the device will be removed from the shared settings in any case. In the case that
settings are shared with other devices, the person is told that the device was removed. If you
revoke a device, this computer will remove it from the list of devices sharing your settings. It is
out for every device that shares them. If another device that shares your settings adds it again,
this computer will again remove it. Pairing the device again does not bring it back. If you attempt
to revoke a device, but this operation fails, this computer will remove it from the list of devices
sharing your settings nevertheless, because the revoke request may have reached its host. As long as
a host lists it as paired and none reports it revoked, this device will be listed on the account
sheet, separated from the devices that have never had your settings. You can select it by pressing
the button “Share again” in its row. This runs the ceremony on the respective platform, with the
reason “Share your settings with”, the device's name and “again”. If the ceremony succeeds, the
computer asks the hosts again and then makes one write: it records the addition of the device and
takes back the membership’s record of the revoke. If the addition isn’t accepted, it leaves the
record of the revoke as it was. The addition succeeds only if at least one host still lists the
device and none lists it as revoked. A device that a host reports as revoked is not offered, and
neither is a device with a revoke request recorded in a host’s feed, because the host may carry the
request out, or may have carried it out and be asleep. A device that was never shared with is kept
out in the same way. The computer records each request it publishes in a host’s feed, by the
request’s own identity, before it sends it, and lets the record go only when the service answers
with a refusal it names, which it makes before it acts, or when the feed shows that the host refused
it because this computer has no owner authority there or the host does not know the device. The
computer lets nothing go in these cases: a feed that does not show the request, a restart, a host
that is asleep, an answer from the service that was lost, or a change of the sync service this
computer uses. The computer keeps the record when a host has acted on the request or refused it
because an earlier revocation covers it. A request that the computer cannot send, because it cannot
first make its hold on the settings durable, is not kept. Until the record goes, the account sheet
names the device with the words “A revoke for it is on record here, so it is not offered again” and
offers no button for it, and the command to share with it again refuses it, a request published
while the person was at the dialog for sharing again included. When the person forgets a host, the
computer lets go of the requests it recorded for that host’s feed. If a view finds that a device is
revoked, either because a host's feed contains a revocation signed by this computer or because the
host on this computer lists it as revoked (regardless of who revoked it), the device is taken out as
described above. Note that there is no way to stop a send of settings or drafts that is already on
its way.

The Devices screen, which appears after the Hosts screen in the desktop navigation, shows one card
for each host with the card for the local host (that is, the host which is on this computer) first.
Each card contains information about how requests reach the host and, if they do so via a feed, what
is currently in that feed including when the host most recently acknowledged requests, how many
requests are still waiting for the host, when the host most recently read its feed and whether the
feed has removed the host. In each card is a row for each device showing the device’s revocation
standing in words, along with a status badge indicating whether the status is sent, acknowledged,
revoked or refused. A request which hasn’t been acknowledged yet is never called revoked, and a
revocation is not considered done until the host has acknowledged it and every session has confirmed
it. A request which appears to have been acknowledged but whose device doesn’t actually appear in
the host’s own list of revoked devices is considered acknowledged, but the status text will
additionally say that the device needs to be revoked at the host. If the host’s feed is currently
unavailable to this computer, the device’s status will be whatever it was when the application most
recently read the feed, along with when that was.

The button in a device’s row is labelled “Revoke with Touch ID”, “Revoke with your password” or
“Revoke with Windows Hello” as appropriate, asking the user to perform the local computer’s ceremony
in order to revoke that device. There’s no need for a second confirmation (“Are you sure?”) because
the operating system’s dialog box will state which device is being revoked and on which host. If the
local computer doesn’t have a ceremony, no button will appear and the screen will say so. If the
feed has removed the host, or if the host’s feed is currently unavailable to this computer, or if
this is the local host and it’s not currently responding, no button will appear either and the card
will explain why. If a revocation request has been refused by the host, it’s possible to revoke it
again, but only if it was refused because an earlier revocation covers it, and the button then
begins “Revoke again”; if it was refused for lack of owner authority, the row will tell the person
to revoke the device at the host instead. If a revocation doesn’t go through, the row will say why
and the screen will look again (since it’s possible that the request still reached its host despite
the failure). Focus then goes back to the revoke button, unless that look finds the request sent, in
which case focus will be set to the status text for that request instead.

The screen will automatically look again ten seconds after the last answer, but only while a request
waits for its host: one that has been sent and not yet acknowledged, or one that a host reached
through its feed has acknowledged and not finished. (The screen only makes one look at a time, in
order to allow for hosts which may be slow to respond, and their answers are shown.) Each look will
connect to all the hosts that it lists, since a host reads its feed when a device connects. A hidden
screen will not look again until it has been shown. Since the local host answers each revocation
request as it is asked, there is no need for the screen to look for it; instead, the row of a device
that the host has acknowledged but not finished offers “Check again”. Any acknowledgement,
completion or refusal of a request, any change in whether the host’s own list agrees with an
acknowledgement, and any failure to revoke will be announced via a live region, and when a
revocation request is sent focus will be set to the status text for that request. Nothing on the
screen moves. This screen does not exist on phones, since a phone has no ceremony to confirm with
and so revokes nothing.

## Sharing a session

There is a "Sharing" tab in the settings of a session. It lists who has access, and then has a form for sharing the session.

The list contains the grants the host holds for the session. Each item shows: the device name, the role of the share (spelled out, with any right the role does not cover named beside it), the end time of the share (either the end of the share, or the end of the device's pairing, whichever comes first), and (if appropriate) buttons to either withdraw the share (if it is not yet accepted), or revoke the share (if it is active). If the share is active and carries `session.share`, it also has a "Hand over control" button. Owner devices are also listed, as having access whatever is done to a share.

When a share is revoked, a separate item is added to the list (the original share is removed when the grant is resolved). It shows when the share was revoked, the authority revision the host gave the revocation, how many workers of the session have not yet confirmed that the share has been revoked and which sessions they are, and, whether or not any is still owed, the sessions whose workers have confirmed it and those whose workers have ended (which confirmed nothing), among those the host listed. A withdrawn invitation and the revocation of a hand-over's giving device are kept and worded the same way. There is also a "Check again" button, to make a new request to revoke the share, which asks each worker again, and a "Dismiss" button, to remove the item from the list. The item says the same whether the result came straight from the host, from a background repeat by the native code, or from a user-requested repeat, except that a hand-over recovered in the background, or after the page started again, cannot name the device that gave control up.

The form offers only what the host would take. A device that is an owner, whose pairing opens every session, or whose pairing has ended is not offered, and its row says why.

The lifetimes shown in the share form are only the lifetimes that will end before the pairing with the selected device ends, minus ten seconds (to account for the time taken to make the request). When the pairing would end before one of the lifetimes does, "Until its pairing ends" is offered as well.

The "Reviewer" role is not offered. If the selected role has consequences, or the invitation lets the recipient answer the agent's questions, the "Invite" button is not enabled until the user has confirmed that they understand the consequences by ticking a box. The tick box is reset every time any setting in the form is changed, even if it is changed back to its previous value.

The consequences are the protocol's own sentences, and the page does not word them itself. The application's native code computes which notices the selected role and options carry (`grant_notices`, a local command that reads the protocol's table, not a request to the host) and the page shows one warning line under the summary of the invitation for each, with the sentence of that notice from the host guide's table, for example "Terminal input runs as your account. Anything this recipient types can do what you can do on this machine." for terminal input, and "This is not a restricted sandbox." in the sentence for prompts, approvals and answers. The tick box reads "I understand this lets" and the device's name "do what the consequences above say", with ", and resize the terminal" added when the invitation includes terminal geometry. When the invitation is issued the page sends back the identifiers of the notices it showed, and the host refuses an invitation whose notices are not the ones the grant carries. The recipient opens the invitation from the phone's "Invitations" list, and its sheet, titled with the host and the session, lists the same consequences under "This lets you", addressed to the recipient and naming the host; the sentence for the delegation notice adds that the phone does not pass shares on and names no host. The "Who has access" list, the phone's "Invitations" list and its "Shared with you" list show each share by what it allows and by its end. What it allows is the widest role whose rights the share carries in full, with each right the role does not cover named beside it: a viewer share that lets the recipient answer the agent's questions is listed as "Viewer" with "also answers the agent's questions" beside it, and a share that carries no role in full, because it has no `session.view`, as "Custom access" with its rights. These lists do not show the notices, which only the form and the invitation sheet show.

With the live view on, the page reads the lines on the session's screen through the session's own worker and shows them in a scrollable box (scrollable both horizontally and vertically, in case the screen has lines longer than the box). Control and direction characters are made visible. A screen the preview had to cut cannot be shared. The host writes the invitation with the screen it kept. After the share is made, that screen will be compared to the screen shown to the user, regardless of whether the result came directly from the host or as a result of repeating the share. If the screens do not match, the host's copy of the screen will be shown, and a "Withdraw" button will appear to withdraw the share. If the application is started again before the result of the share is read, the user's copy of the screen will no longer be available, so they cannot be compared. In this case the row of the attempt says so and offers Ask the host and Withdraw. Once the host answers, a message says the two could not be compared, shows the host's copy of the screen, and offers "Withdraw".

Device names are whatever the device's owner typed, and may contain characters that affect the direction of text. To prevent these being used to confuse the user, a character that affects the direction of text is shown as its character code wherever the page says the name.

The four actions that change who holds a session (inviting a device to a share, accepting an invitation, withdrawing or revoking a share, and handing over control of a session) are attempts, and native code keeps its word about each one. When an attempt is made, the native code will create a file in a directory for the host under `kept-attempts` in the application data directory, containing the request and the name of the host it is for, and the user that the attempt is for. It will then send the request. If the host replies directly, the reply will be returned from the method that made the attempt, and no record is left. If, however, the attempt does not get a reply, the method that made the attempt will return it as unfinished. The native code will then, in the background, ask the host again with the same request, up to three times, each on a connection opened for it, and then read the state from the host to determine the result. While an attempt has not yet finished, it will be shown in the list of attempts, and the page says until when it can still happen; once that time has passed it says the attempt may have happened and that only the host can say. There will also be buttons for Ask the host, which is always the person's choice and sends nothing but an exact repeat, and Hide, which takes the row out of view and releases nothing. Hidden attempts will be counted, and will be shown in a list of hidden attempts, with a button to show the attempt again. A record that this build cannot read is counted on the page and left as it is. The user's choices to show or hide attempts will never be overridden by the native code, even if the native code writes to the kept attempts. When an attempt finishes, it will be shown, even if it had previously been hidden.

A hand-over that is still being asked for can be cancelled, but cannot be hidden. A hand-over left behind when the application was started again while one was being asked for will have lost its reference, and so cannot be completed. It will be shown in the list of attempts, with a button to cancel it, removing the record of it and allowing another hand-over of the session to be made.

Even if the host has stopped listing an invitation, the application can send an acceptance of it, if it has listed the invitation before. The host would know if it was withdrawn, expired, already used, or belongs to a session that is no longer open, and the person is told its answer in the host's own words. However, if the application has not listed an invitation, the application refuses it without sending an acceptance to the host.

It is not possible to make a second invitation to the same session and device, or a second hand-over of the same session, until the first can no longer happen, even if the attempt is hidden or the application is started again. However, the attempts will not be repeated after the application is started again unless the user requests them to be.

An attempt is said not to have happened, as far as the host shows, only after the bound that the window sets has passed, and an attempt whose outcome cannot be told is shown as unknown. A revocation or a hand-over that the host shows as made, with its answer not read, is not called done: the page says that the host has recorded it and that whether each session worker has stopped acting under it is not known. If the host's result carries something the person is owed (for example, the screen the host kept with a live invitation, or how far the session workers have got with a revocation), the record stays after the attempt ends, and the host can still be asked for the result until the page has shown it, so a restart before the page read it loses nothing.

A hand-over asks the host to describe the plan and put it to the owner devices, and sends nothing that changes who holds the session. The page holds a reference to it, and the plan, the action and the parameters stay in native code. It asks every second whether an owner device has answered, and when one has, native code checks that the plan the host described names the session, the grant and the receiving device that were asked for, and sends the transfer once. The hand-over leaves native code's table in the same step that keeps the record of the transfer, so a cancel either came first and nothing is sent, or comes later and finds nothing to cancel. The panel tells the person how the send went whether or not it is still on screen, and leaving it before the send lets the hand-over go. What the page has been told of a result is kept for as long as the page lives, so leaving the tab does not lose it. A hand-over that has not been answered when its challenge runs out is shown as that, and Ask again starts a new one. If the host does not answer the request for the owner devices' confirmation, only its answer to the first request is final. When the repeats run out, the page says it is not known whether an owner device was asked, and that one can still be shown the request for up to two minutes, though nothing this application sends will hand anything over.

## Saved launch commands

A host keeps a list of launch commands beside the agents it offers: each has a label, a program and
separate arguments.
To help distinguish saved commands from agent shortcuts (in case you give them the same label),
the program is shown under each command’s label in “Saved commands” on desktop.
The host keeps the list in a store of its own, `launch-commands.json`
in the environment's state directory, with a revision that is a random non-zero number made for
each change. The revision is compared for equality only. A release that does not name the store
leaves the file alone, so a rollback keeps the list and hides the buttons until the next update.

**What a press sends.** The same launch rules apply to a saved command and an agent shortcut on the desktop.
The button is
lit only at a verified empty prompt, on the link that holds the session's input, and the press quotes
the prompt generation and the buffer revision of the newest read. The vector the press sends is the
program and then the arguments, as saved; it goes through `shell.launch` unchanged. The page draws
the group from the newest answer to the read of the list, and a press sends only a vector that the
newest list holds: a command removed or changed elsewhere sends nothing, and the list is read
again. The list is read on its own cadence, which output on the screen does not wake, when the
connection changes and on "Try again". A change made in Settings, or elsewhere, reaches the group
at its next read. A connection without `host.manage` is not
offered the group and does not read the list, and a host that does not serve the list, or refuses
the read for a right, is remembered until the connection changes: nothing is drawn or said. A list
that cannot be read says so ("The saved launch commands could not be read.") beside the installed
agents.

**Each shell.** The managed integration types every word of the vector in single quotes, so nothing
is expanded: a leading `~`, a `$VARIABLE`, a zsh global alias at an argument position, a first word
`X=1` or a reserved word is typed as text. The shell then looks up the program: a function or a
builtin named like it runs in its place in bash and zsh, an alias and a reserved word never do, and
in fish an alias is a function, so it runs. A program that cannot be found is the shell's own
"command not found". PowerShell resolves the program to an application or an external script and
types its full path, so a shadowing alias or function is bypassed (the module keeps a name that
already resolves to an application or script as it was supplied); a program word that begins with
`~` is looked for under the home folder, and the Settings section says so where the session runs
PowerShell; a program that names no
application has no line, and a `.cmd` or `.bat` program has none either when an argument is empty,
holds white space and ends in a backslash, or holds a character that `cmd.exe` reads again, or when
the program's own path holds `%` or `!`. Nothing changes the directory: the line is typed at the
prompt where the shell is. For a stock shell the page shows each saved command as the line to type,
with every word quoted for that shell.

**The Settings section.** Session Settings has a "Launch commands" section, and the phone's
Settings sheet shows the same list. It opens with whose the list is: the commands are saved as
written and shown to the host's owner devices, and a secret does not belong in one, since the
command is typed in the terminal when its button is pressed. Where the connection is the local
owner's, the section holds a form with a name, a program and one field for each argument, with a
preview that only shows what would be saved, and a remove control for each saved command. The form
says before the host is asked what the host would refuse: a control, format, invisible or
line-break character is named by its code point and its place in the field as typed (the label is
not trimmed first), a size past a limit says the rule, and a label equal to a saved one in lower
case says that saving replaces it, in the spelling saved. The check is feedback only. The host is
the authority, and a refusal that the form did not foresee is shown in the host's words. The list's
limits are 32 commands, a label of 1 to 48 characters, a program of 1 to 512 bytes, 16 arguments of
at most 512 bytes each, and 3,072 bytes in all.

**Saving.** The form keeps the revision of the list the person saw when they began to edit, and a
read that answers while they edit does not change it. A save names that revision; a remove names the
revision of the list on the screen. A host whose list has moved on changes nothing and answers with
the list as it stands: the form says the commands changed while the person was editing, or for a
remove since the list was shown, and shows the list, and the next save names it, so a change made
elsewhere is never overwritten unseen. An answer that is lost or unconfirmed is
told as that, and the list is read again.

**Who may change the list.** The two changes are made through the application's own commands
`launch_commands_save` and `launch_commands_remove`, which take the list's revision and a label or a
command and no path or method. They are refused on a host this device is paired with, before
anything is sent, and the host accepts them from the local socket only, so the paired-device API
cannot save or remove a command. A paired device that holds `host.manage` can read the list through
`launch_commands_list`, and the phone shows it and cannot change it; a device that holds a share of
a session only is refused the read. `kr launch add`, `remove` and `list` refuse inside a session.
The guard stops an accident and is not isolation: a program under the same account can reach the
local socket and the file. The host's owner devices receive the exact command lines, so the list is
not a place for a secret.

## Settings and settings sync

The colour mode setting can be set in one location: `settings.json` in the application data
directory. When the application's window is opened, the colour mode is already in the window's
document, as data the page reads and never code it runs, so the initial draw of the window will be
in the correct colour mode. The colour mode is changed by a command, which writes the new colour
mode to `settings.json` before doing anything else, or by a sync step that follows another device.
No state is stored in webview storage, all reads will be from `settings.json`. If multiple
companions are running on the same device, a choice made in one is found by the others. When the
colour mode is changed, it will take a lock on `settings.lock` to prevent race conditions.

The settings can be synchronised across devices, which stores an encrypted copy of the settings in
an encrypted collection on a settings sync service, which another device that is a member of the
collection reads. Syncing is disabled by default, to enable it navigate to the Account sheet and
turn it on. No account is needed, requests to the settings sync service are authenticated using the
signature of the device making the request, no token is ever transmitted. The collection is stored
on the settings sync service specified by the sync service setting at the time sync was turned on.
Changing the sync service setting later will not migrate the collection to the new sync service. The
logic for settings syncing is in `src-tauri/src/settings/sync.rs`, which records the collection
under `settings-sync/` on this computer before any requests are made, and each step holds a lock on
`settings-sync/sync.lock` while it runs. A sync step is run every 5 minutes while the application is
open.

A sync step performs the following steps to bring the settings on the device and the settings sync
service into a consistent state: If there is a pending response from a previous write, query the
settings sync service for the response. If a version another device wrote is waiting for a choice
and differs from this computer's settings, nothing else happens until the person chooses. If the
settings on the device differ from the last known consistent state, perform a write to the settings
sync service to publish the changes. The service refuses the write when something was written to it
in between, and keeps what the other device wrote beside this device's own for the person to choose
between. Otherwise perform a read from the settings sync service to sync the settings on the device
to any changes made by another device. A clock never decides between two devices.

When there is a conflict between the settings on two devices, the user is prompted to resolve the
conflict in the settings card of the Account sheet. The conflict is resolved inline, with each
option rendering the settings as they would appear. The options are not selected by default, the
first option is the settings currently on the device. Each option shows a time, only so the person
can recognise it. The buttons to resolve the conflict are labelled with the action they will take.
Once the conflict is resolved, all other versions of the settings are discarded. If the service
cannot be told of the choice, the choice stands and the next sync step sends it.

Drafts can be kept in step between devices through the same collection as the settings. This is a
second choice, made in the settings card of the Account sheet once settings sync is on, because an
unsent prompt is more sensitive than a colour mode. When this computer publishes a draft, it is
sealed with the collection's key, and only this computer can change it. A draft that another device
published arrives as a copy kept beside this computer's own drafts. It is never opened in a composer
and never sent. The logic is in `src-tauri/src/settings/drafts.rs`, and its records are under
`settings-sync/drafts/`.

A draft is written for a session, a session lives on one host, and each host has its own privacy mode. So each host's drafts are published through a sync store of their own, fenced at that host's privacy generation. The Settings Store is not fenced because the Colour Mode does not contain any Session Contents.

This computer does not guess which host a draft is for from the host that happens to be connected when the draft is saved. It asks the connected host whether it holds the draft's session, with `session.read`, and keeps the answer together with the session it was about. If a Draft is sent to a Session that belongs to another Host, the Draft has no Host until the answer for the new Session is received. This computer reads a host's privacy mode with `host.info` over the same connection. This information can be read by any paired device, and does not require the right to manage a host. If the host is changing its privacy mode, the computer will consider it private until a later answer. If the computer is unable to read the privacy mode of the host (because it is not connected to it, because the host does not say where its privacy mode stands in `host.info`, or because the host does not answer), the computer will treat the host as private, whatever rights it holds on the host. Drafts for a private host, for a host that cannot be read, and for a host that has not yet said it holds their session stay on this computer, and the settings card says how many and why.

Every answer from the service is held until this computer has read the host's privacy mode again and moved the host's store to it, unless the store is already fenced. A host that went private while a publication was out therefore has the answer discarded, and nothing is noted of the draft. A host that cannot be read at that moment is treated as private until the next read: the draft is noted as published when the service applied the write, and what an answer brings down is withheld. A store that cannot follow a host whose state was reset is fenced at the generation it holds, in the same way. Publications that left without an answer are asked about at the start of every pass, in the store of every host that has one.

When a Draft is sent or thrown away, the Service is informed so that it can remove the Draft. Because only 256 objects can be stored in a Collection, it is important to remove the Drafts. The removal is stored in the `removals.json` file before the Draft is removed; if the removal cannot be stored, the Draft is not removed. The removal is owed until the service has made it, and it is retried while the host is private or cannot be reached. Each removal is compared to the newest known place for the Draft on this computer, which can be a Note for the Draft, a Note in the removal, or a place in the Sync Store of any Host for a Publication. A publication that has not been answered is waited for, and one that ended without an answer is found by asking the service what it holds. The removals do not need allowance from the Settings Sync. So if the allowance is spent, the removals can still be done.

The sync service keeps a copy of a write it refused, so that the person can choose between versions, and privacy mode lists that copy among what has left. The settings store and each host's drafts store record it, and `retained_sync_copies` lists them from those records, without asking the service, for the page to show beside what the host lists. Deleting one goes through the dialog a host's copy goes through, with no host asked, so it works whichever host is connected. A settings copy is dropped in the step that asks: the choice is recorded, then the service is asked, and a service that does not answer leaves the copy listed. A drafts copy is recorded in the store of the host the draft was for, and the pass that follows asks the service and asks again until the service has dropped it. A copy is offered while the sync that holds it is on, which for a drafts copy means settings sync and drafts sync both. A record of those stores that this build cannot read is listed beside the copies, as one nothing can be asked of, and when the stores cannot be read at all the page says so and offers to try again, because an empty list would read as nothing having left.

A second device of the same person joins the settings in two steps, and the person has to be present for both. On a computer that holds the settings, the account sheet lists the devices the person's hosts list as theirs that do not hold the key yet. "Share settings" runs the platform's ceremony with "Share your settings with" and the device's name as its reason. After the person confirms, the hosts are asked again, and the key moves on to a new epoch that includes the device only if they still list it and agree on its keys. On the other device, the sheet offers the settings once the sync service lists them for this installation, named for the device the collection was started on, and "Join" runs the ceremony there. Only macOS and Windows have the ceremony, so a computer on any other platform, a phone among them, is offered neither "Share settings" nor "Join", and the sheet says to do it on a Mac or a Windows computer; and a computer that holds the settings offers no device on another platform to share with. A computer that holds no shared settings, or was taken out of them, looks for an offer when the person presses "Look for my devices" and, with settings sync on, when the sheet first opens; with settings sync off it sends nothing to the service until they press. A computer that starts settings sync of its own cannot join another's yet, and cannot leave its own, so to share settings between two computers the person starts settings sync on one of them only and joins from the other. While an offer is waiting, the sheet says this beside "Keep settings in step".

A device is added only when a host lists it with all four keys and with the right to manage the host, a right that has not run out with its grant, and when every host that lists it gives the same stored-envelope key. The page names a device by a reference and never holds a key. The sheet takes a device out after one question and without a ceremony, and so does the next check when a host reports the device revoked. A device taken out of the collection keeps every key it held, so this computer believes only what was sealed since the last time it saw a device taken out. It works that out from the devices each key record lists, by both their keys, and when it cannot tell what happened between two looks, because more than one record passed, it believes only the newest epoch. The settings sealed earlier are sealed again by any member that holds them and last agreed with the service about them, not only the one that wrote them, once the service still holds exactly what that member agreed with. A device that joined after, and a member that cannot read what the service holds, wait and say so, and write nothing over it. When the service holds settings from before the floor that this computer cannot believe, because the device that wrote them was taken out or this computer missed the records in between, the member waits and writes nothing, and the next change the person makes here goes over them and says which writes it went over: every write after the last one this computer read, up to the one it replaced. A device that holds one of those writes keeps the change beside its own settings, and asks its person to choose, which it also does for a later change made from the settings that went over it, or chosen beside it. A device that holds none follows the change and is asked nothing, so the last write of a device taken out is offered to nobody. A computer that holds no settings of its own asks the service what it holds at every step before it makes its first, and waits while it cannot read the answer. Drafts sealed earlier are not asked for again by the devices that did not write them, until their writer changes them, and a device that cannot read one reports nothing.

This computer asks the host it is connected to over the connection it already holds, when its grant manages that host, and every other host it owns over a connection made for the question, all at once, and no more than once a minute while nothing is pending. A host that does not answer says nothing about any device: the membership is told that one was silent, and a device that this computer's hosts vouched for before, and that no answering host mentions, is not taken out for it, while a device an answering host mentions is judged by what that host says. Silence keeps such a device in the shared settings and the next key is wrapped to it, but it accepts, opens and adds nothing: a record, a key or an addition still needs a host that answered to list the device, and a record from a device that this computer's hosts vouched for and only the silent host lists waits for that host, with nothing built over it or over any record on top of it. A host that stays silent therefore keeps the devices only it lists in the shared settings, until it answers or the person unpairs it, and a computer does not join the settings while a host of its own is silent or refuses to list. A host that answers that it will not list its devices to this computer has answered, but says nothing about the devices only it lists, as a silent host says nothing, so they are kept in the same way. When no host lists, because every host it owns refuses or one refuses and another is silent, this computer checks nobody, publishes nothing and says so, and takes nobody out for it. A host that refuses the connection for another reason, or does not find this computer paired and so ends the connection before it answers, counts as silent. A computer none of whose hosts answers checks nobody and adds nobody.

## The sync service and recovery

The sync service is a setting of its own. It is the managed service, `https://reach.kala.to`, until
the person picks another, and the choice is kept in `sync-origin` in the application's data
directory. It is not taken from the account's origin, the pairing service or a host. The Account
sheet shows it with a Change control, as the pairing screen does for its service, and accepts an
https origin or an http one on this computer.

Recovery keeps the owner's seed on this computer and an encrypted bundle at a stable locator on the
sync service. `src-tauri/src/recovery.rs` does it with `kr-client`'s `BundleStore`, which owns the
bundle's rules: writes that compare the revision they replace, and a record of any write whose
answer never came back.

- Turning recovery on writes `recovery/recovery.json` first (the service, a locator drawn for the
  bundle, and whether the first write is known to have landed), flushed to disk before the first
  request. It then makes the seed and keeps it in the device's secure store, and puts the first
  bundle at the service. A kit exists only once that write has landed. A start that did not finish
  goes on with the locator it began with, and a bundle that landed unrecorded is read with the
  seed and kept; a bundle the seed does not open is left alone and no kit is offered for it.
- Each step holds `recovery/recovery.lock` for as long as it runs. A second companion on the same
  machine waits for the step in hand, so two of them never each draw a locator and commit a bundle
  of their own.
- A write whose answer never came back shows as unsettled, and nothing else is written until the
  person settles it. Settling asks the service to fence the write's identity, and reads the bundle
  back where the fence does not say what became of the write. A restart keeps the write unsettled.
- Saving the kit writes the seed, the locator and the service to a file at a destination the save
  dialog returned. The file is flushed to disk and, on Unix, has the owner-only mode (0600); on
  macOS its access list is removed first, and the save fails and leaves the file's contents as they
  were when the list cannot be removed. On Windows a new file has the permissions of the folder the
  person chose, and a file that already existed keeps its own. The page is sent none of its
  contents.
- Saving the kit as a QR code draws the kit's own text, the document a person could have typed, at error correction level Q as an SVG with a four-module quiet zone, and writes it where the save dialog put it with the same owner-only rules as the text kit. The file has a print size, about six centimetres across for a typical kit. The code holds the whole kit, the seed included, and the card says so. The SVG text that holds it is built in one buffer, sized beforehand and cleared when it is dropped; the encoder's own copies of the kit (the bit buffer and codewords it builds from the kit text, and the `qrcodegen::QrCode` it returns) are ones this program cannot clear, and they are freed without being cleared.
- An offline copy is a file of ciphertext. The card lists the archives the recovery bundle names, each with the newest generation the service holds of it, and writes the bundle alone or the bundle with one archive's newest generation to the file the save dialog returned. This computer reads the service with the account to make it, authenticates the bundle with the kit and opens the archive's manifest in memory to find the objects it names; nothing decrypted is written or sent, and the file holds no kit text. Reading the service is not a host's privacy-mode matter, so privacy mode does not stop it. The file opens with the kit alone, with `kr backup restore --from-export`. An archive of more than 256 MiB of ciphertext is refused by name: it has no offline copy and restores from the service only, so with the service gone it cannot be restored.
- A companion from before `checkpoints.json` existed does not read that file, which holds the
  checkpoints the hosts gave this computer (see [the pairing reference](../pairing/README.md#whose-checkpoint-a-paired-hosts-backup-counts-for)).
  Rolling back to one leaves the file in place, and that companion's archive list and offline copy
  are held only to the recovery bundle's checkpoints and offer the newest generation that those
  checkpoints allow. Update again
  and the file is read as before; nothing needs to be paired again.
- Covering the host on this computer (`recovery_cover_host`, `Recovery::cover_host`) is how the
  host's backup writer is made recovery-enabled. A kit opens the archives a host makes only if the
  host was set up under that kit's recipient, so naming the writer in the bundle is not enough, and
  the command does both. It reads the host's status over the connection to the host on this
  computer, refuses to declare anything when the host cannot be covered as it stands, commits the
  bundle naming the host's archive, producer and writer, and then sets the host up under this
  computer's recovery with the very bytes that landed. The Recovery card says the host is covered
  only after the host has said it is set up. The page names nothing but whether a replacement is
  asked for. A host that selects no storage service or another than the bundle's, that holds no
  usable sign-in, whose setup has not ended, or that was set up under another kit is left as it is,
  and the card says which. A host set up under another kit keeps its archive and its recipient, so
  the only way to put it under this recovery is a replacement: the card offers it as a second,
  confirmed choice, and the host then starts a new archive under this recovery. What it backed up
  before stays at the service and opens only with the earlier kit; the host stops adding to it and
  does not remove its old backups. A host that declines, or refuses the call in its definite word,
  has recorded nothing, so the bundle is written again without the archive it was made to name, and
  the card says why the host declined and that its backups were not changed. A setup whose answer
  was lost, or that the host refused for now, keeps its entry in the bundle until the next try finds
  the setup if it landed; if it did not land, the entry names an archive the host never made, which
  a restore lists as holding nothing. A setup is
  told from another by the recipient's public key that the host's status carries, and not by the
  fingerprint, which is 40 bits of it: the fingerprint is for people. The card covers the host on
  this computer only: a paired host cannot be asked for its status.

The bundle is reached with this device's signature and the account's token, and the token goes only
to the service the account is signed in to. When recovery has no record yet and the sync service
setting names another service than that one, no request is made and the refusal names the setting. A
sign-in that does not carry the right to write the account's backup storage sends nothing either,
and the person signs in again with that right. The record names the service for the bundle from
before the first write leaves, so choosing another sync service later does not move the bundle; the
kit still points at the service it was made for, and the Account sheet says so. The same check is
made for the record's service before each later step that would reach it (going on with a start
that did not finish, settling a write, covering the host, listing the archives and making the
offline copy): a record that names one service is refused when the account is signed in at
another, whatever the setting names. That refusal names the service the record names and the one
the account is signed in to, and says that recovery waits for a sign-in at the record's service; it
does not ask for a change of the setting, which cannot move the bundle. A record that is made and
not kept is finished only by a build whose account origin is the record's service: nothing in the
application clears it, and deleting the account clears only a record whose owner is noted, which a
record not yet kept never has. Saving the kit reaches no service, and the kit goes on naming the
service the record names. A phone shows the setting and offers no recovery.

## The managed services the application holds

`kr-client` names the clients of the managed services as traits (account login, relay leases, push,
encrypted sync and backup, managed inference), and the application works without any of them. Each
use takes its client from the place that decides it, and a fork replaces a client by supplying its
implementation of the trait there: `src-tauri/src/services.rs` for the sync service,
`push::Wiring` for the push gateway, `voice::Service` for the voice broker, and `build_account` in
`src-tauri/src/lib.rs` for the account. The calls a desk makes through those seams then go to that
client.

- **Sync and backup.** `SyncServices` gives the client of the sync service at an origin, as a
  `SharedSyncService`. `installation(&origin)` signs as this installation, and
  `presenting(&origin, tokens, scope)` also presents the account's token for `scope`, which
  recovery's bundle store uses. Settings sync, its drafts and its members, and recovery's bundle
  store ask only through it. The origin is an argument because a record keeps the origin it was
  made at: a record made while the setting named one service goes on asking for that service after
  the setting names another, and only a new record reads the setting. `ManagedSyncServices` is the
  production implementation. `AppState::sync_clients_replaced` installs another, and only before
  the first desk asks for its clients: the first installation stands, and a call after
  `AppState::sync_clients` has run changes nothing.
- **Push.** `push::Wiring::gateway` makes the client of the push gateway for an origin and the
  installation's signer, `push::gateway_over` makes the managed one over a transport, and
  `PushDesk::client` asks `Wiring::gateway` for a client at the origin the phone talks to now.
- **Managed inference.** `voice::Service::with_brokers` gives the voice service another way to make
  the client of its broker, and `Calls::broker` asks that factory for a client.
- **Account login.** `Account::service` is the client the account signs in through.

These stay outside the seams, each making its own client, and a fork that points one at its own
service changes it where it is made:

- the mailbox reader (`src-tauri/src/mailbox.rs`) and the authority feed
  (`src-tauri/src/revocation.rs`), which make their clients at the sync service's origin; the feed
  also publishes;
- the pairing admission (`src-tauri/src/device/mod.rs`), a `ManagedPairingAdmission` over the
  managed service's origin that the release matrix gates (a build that no tier of the accepted copy
  lists sends it no request), and the pairing room: `Parts::platform` makes its `RoomConnector` in
  the same file, and `kr-client` opens the sockets at the attempt's origin, which for a typed code
  is the one this computer is set to use (by default `DEFAULT_RENDEZVOUS_ORIGIN`) and for a
  scanned or pasted code the one the code names;
- account deletion (`src-tauri/src/lib.rs`), a `ManagedAccountDeletion`;
- recovery's reads of the bundle for the archive list and the offline copy, which go through
  `kr-client`'s `AccountSource` and its own clients;
- the answer to a push challenge, which the native receivers post (`companion_platform::push`), so
  the companion's push client never calls `PushService::answer`;
- the voice control socket, which `Service::connector` opens and over which the call sends its
  `VoiceCommand`s.

Relay leases, managed storage and the backup manifest are not held here: a host keeps the leases of
the pairs it serves and makes the uploads of its backups. The lease desk builds the membership
lease client for each account mark.

The Account sheet lists, under "Managed services on this device", the services the application can
hold a client of: account login, push registration, sync and backup, and managed inference. The
`account_services` command puts clients into a `ServiceClients` (`services::Held::of`) and gives
`ServiceClients::availability_of` for each. The account's client is the one the application holds.
For each other service `Held::of` makes a request of the factory its desk uses, and a factory may
answer with a client the desk already holds: of the installed `SyncServices` for the sync client at
the origin the setting names now, which after a change is not the origin of a record made earlier,
and through `PushDesk::client` and `Calls::broker` for the push and inference clients. A service
whose client exists reads as configured, which says nothing of whether a call will succeed. One with
no client reads as the library says, with what a person can do instead. It has none when its desk is
not open on this device, and also when its factory could not make the client: the error is dropped
(by `Held::of` for the sync client, by `PushDesk::client` for push and by `Calls::broker` for
inference), and the sheet does not say why. The list asks no service, has no control, link or form,
and nothing consults it before local work. The sheet leaves it out when the command fails. Under it
the sheet says these are the managed services an app can use and that a host keeps its own relay
leases, so none is listed.

## What a phone reads once

A record the start reads once from a file is marked unread when the system refuses the read, never taken for an empty one. It is read again at its next use, and nothing is written over it before.

## The design system

The design system is Newsprint, with light, dark and system modes. `src/styles/tokens.css` holds
every colour, the motion durations and the target sizes; `base.css` the document and the type scale;
`components.css` the components; `views.css` the screens. A component never names a literal colour,
so light, dark, high contrast and reduced transparency are one implementation.

Three rules run through the motion:

- A transition is 120 ms for a press, 160 ms for a state change and 200 ms for a surface arriving.
  Nothing is slower.
- A keyboard-driven change is not animated at all. A key is repeated hundreds of times a day, and
  an animation on one reads as the application hesitating.
- Streamed text and the terminal never animate.

The one gesture is the settings sheet. It tracks the pointer one to one, resists past its own edge,
decides from the velocity at release, and can be caught and reversed mid-flight, because it runs on
a critically damped spring that starts from the value on the screen. With reduced motion nothing
moves by itself: it cross-fades in and out. A drag is still the person's own motion, so the sheet
follows the pointer and back, stops dead at its edge rather than stretching past it, goes back at
once when let go short of a dismissal, and fades where a dismissal leaves it.

On the phone the settings are not a destination. A session's top bar carries a Settings control
that opens the same sheet over the session, with the appearance choices: the session stays behind
it with its draft, and the choices sit three across while each names itself whole and wrap onto
another row at larger text. The system's back closes the sheet first and leaves the session on the
next. A sheet rests clear of the bottom inset the platform reports.

Where the platform pans the phone's page to keep a focused field in sight, the shell goes with the
visual viewport by as much as it was panned, so nothing of it is above the screen, and what the
keyboard takes of the height is at its foot, the composer above it. This holds where the platform
shrinks the layout viewport to what is visible while it pans, as iOS does the first time a field
takes the focus. Where the session is taller than the room above the keyboard (larger text, a phone
on its side), the session scrolls and the field being typed into is scrolled to, rather than asked
to scroll itself into view, which would pan the page again: the field rests on the keyboard's top
edge and the rows above it go out of view first.

At larger text sizes the phone's inbox breaks a long word, such as a path or a command, where its
row ends instead of running past the screen, and the count on the Attention tab is a circle that
grows with its digits, up and away from the tab's glyph.

## Running it

From the repository root:

```sh
pnpm install
pnpm -C apps/companion tauri dev
```

That builds the interface, starts the desktop shell and connects to the controller on this machine.
Without a controller the window still opens and says it is not in contact, which is the state it
has to have anyway.

The interface on its own, in a browser:

```sh
pnpm -C apps/companion dev
```

## Checking it

```sh
pnpm -C apps/companion lint        # ESLint, type-checked
pnpm -C apps/companion typecheck   # both projects
pnpm -C apps/companion test        # unit and component tests, and the semantic-display benchmark
pnpm -C apps/companion e2e         # Playwright, against the built bundle in Chromium and WebKit
pnpm -C apps/companion build       # the production bundle
cargo build -p kr-worker         # the worker the backend's session cases start
cargo test -p companion-tauri      # the backend, including the boundary
```

The push legs run on a device under the device lease: `scripts/e2e-push-device.sh ios` or `android`, with
`KR_WEB_TREE` naming a built web checkout. `scripts/e2e-push-android-receiver.sh` runs the receiver's
instrumented cases.

On macOS the same command opens real windows for two checks with a main thread of their own.
`tests/navigation.rs` holds what the web view does with the navigation handlers. `tests/host_events.rs`
has a scripted session worker push events on a link the application reached as it reaches a real
worker, and a page in a real web view, allowed only what the interface's capability allows, listen
for them through the event API as the interface does: it checks that the page receives each event in
order, with its stream, sequence and type, and its payload as JSON or as null. On Windows
`tests/host_events.rs` runs the same check in WebView2.

On Windows the same command also runs `tests/windows_hello.rs`, which reads what Windows reports about
Windows Hello and checks that the page is sent that ceremony or none. Its tests that raise Windows
Hello's dialog are ignored: they need a signed-in desktop with Windows Hello set up, and the file
says how to run them there. They check that the dialog prints the exact message the review gave
Windows Hello.

The end-to-end run builds a second entry, `harness.html`, which is the same application against a
host that answers without a machine behind it. The production build has one entry and does not carry
it.

Screenshots from the end-to-end run go to `/tmp`, named for what they show.

## Building the application

```sh
pnpm -C apps/companion desktop build
```

The command runs `tauri build` with some defaults. Build for the target of the machine it's running on and bundle the all targets of `bundle.targets` from `tauri.conf.json`. This is all supported targets, on macOS that's the app bundle and `.dmg` disk image, on Linux that's `.deb`, `.rpm` and AppImage and on Windows that's the MSI and NSIS installers. All other options are passed to `tauri build` and it's always run with the cargo runner. The `--runner` option, `--no-bundle`, `--bundles` with no value, anything as the first word that's not `build` and `--config` / `-c` are not allowed. Also the `TAURI_CONFIG` environment variable is not allowed because it allows changing the config and potentially disabling the bundle. Also, after a bare `--`, only the words that change no output are passed on to cargo (`--locked`, `--offline`, `--frozen`, `-v`, `-vv`, `-q`, `-j N` and `--jobs N` with their `-jN`, `-j=N` and `--jobs=N` forms, `--keep-going`, `--timings`, `--color WHEN` and `--message-format FMT`) and every other word is refused, because it can change the environment, the compiler flags, the target, the profile or what is built (`--config`, `--release`, `-p`, `--lib` and `--manifest-path` among them). Also `--target` with a Windows target triple is not allowed on a machine that's not Windows, and on Windows an MSVC target other than `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc` is not allowed. Also the `CARGO_BUILD_TARGET` environment variable is not allowed because the Tauri command line doesn't read it and the bundle would be made from the program of another build. The build always gets this application's own project in `TAURI_APP_PATH`, the directory of its interface in `TAURI_FRONTEND_PATH` and `NODE_ENV=production`, and it never gets `KR_COMPANION_HARNESS`. The command prints a line when it replaces a value of these. Without that, the Tauri command line could build another checkout's project or another directory's interface, the interface's build could emit a development bundle, and a harness build would write the interface to `dist-harness` while the bundle takes it from `dist`, so it could bundle an interface that an earlier build left there.

On Windows the command first runs `scripts/place-libsodium-archive.sh` to place a prebuilt archive in `SODIUM_DIST_DIR` or a directory in the home directory whose name is based on the digests of the archive. A relative `SODIUM_DIST_DIR` is read from `apps/companion`, where pnpm starts the command, and is made absolute. A name that starts with one separator but has no drive, such as `/c/cache`, is read from the root of the drive of that directory, the way a Windows program reads it, and not through the mount table of Git for Windows. A name with a drive and no separator after it, such as `C:cache`, is not allowed, because it is relative to the current directory of that drive and the command, the script and the build don't read it alike. The script will refuse any file that doesn't have the expected size and SHA-256 hash. The build is given that directory. The build script of libsodium won't run again if the directory changes so the command also removes the previous `libsodium-sys-stable` build from the target directory for the same profile and target. It will then link the checked archive. It requires `bash` from Git for Windows, `curl` and `cargo` to be on the path. Also the `SODIUM_LIB_DIR` and `SODIUM_USE_PKG_CONFIG` environment variables are not allowed because they allow linking a different library.

What each platform needs:

- macOS: Install Xcode command line tools. No signing identity is needed with `--no-sign`. The disk
  image script drives Finder unless the `CI` environment variable is set to `true`. Use `--bundles
  app` to only build the application bundle.
- Linux: Install the same dependencies as the Linux CI job. See the `libwebkit2gtk-4.1-dev`,
  `libgtk-3-dev`, `libayatana-appindicator3-dev` and `librsvg2-dev` packages and their transitive
  dependencies. The AppImage bundler downloads its tools.
- Windows: Install the Visual C++ build tools. The bundler downloads the WiX and NSIS tools from
  GitHub when the executables don't exist yet. The installer downloads the WebView2 bootstrapper if
  WebView2 is not installed on the machine.

The `companion-bundle` workflow builds and reads the Windows bundle. No job builds a macOS or a
Linux bundle.

This application links the C runtime statically. The `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc` targets of the `.cargo/config.toml` of the workspace enable the `crt-static` target feature and the C libraries that the workspace links also use that runtime. That includes the prebuilt libsodium library, which the application links. It does not include llama.cpp: `kr-describe-model` compiles that library into its own `kr-describe-inference` program, and the application compiles none. This means that there's only one runtime, one heap and one copy of the runtime state. It also doesn't import any runtime library so the application can run on a machine that doesn't have the Microsoft Visual C++ redistributable installed and the installers only need to include the application. It does mean that when there's a security issue in the runtime that the only way to get it fixed is to build a new release. Tauri's `STATIC_VCRUNTIME` environment variable links the Microsoft Visual C++ runtime library statically but it links the universal C runtime dynamically, so the application would import the universal runtime's `api-ms-win-crt-*` libraries. The Tauri command line sets it to `true` for the desktop build unless it's already set to `false`. The build script refuses a build that asks for it (set to anything but `false`), so this command sets it to `false` on Windows, whatever the environment holds. If it was set to another value it prints that it's replacing the value. Each build, on any platform, prints a warning from tauri-build that `STATIC_VCRUNTIME` is deprecated, that's expected while the variable is set. If `tauri build` is run directly on Windows without this command and `STATIC_VCRUNTIME` isn't already set to `false` then the build script will abort the build with a message that names this command.

On Windows the build takes its rustflags from the repo's `.cargo/config.toml` file alone, as far as the environment and the command's arguments reach. If `RUSTFLAGS`, `CARGO_ENCODED_RUSTFLAGS`, `CARGO_BUILD_RUSTFLAGS` or `CARGO_TARGET_*_RUSTFLAGS` is set in the environment, the command errors and explains. The first two replace the `crt-static` target feature and link options from the config file without warning. The other two would be a second source of rustflags, which this command does not take. If `LINK`, `_LINK_`, `CL` or `_CL_` is set in the environment, the command errors and explains, because the linker reads `LINK` before and `_LINK_` after its own options, and the C compiler reads `CL` and `_CL_` the same way. The same holds for `CFLAGS` and `CXXFLAGS`, also with the `HOST_` or `TARGET_` prefix or a target suffix of the two MSVC targets, because the `cc` crate adds their flags last, after its own runtime option. If the target feature has been removed by some other means, the `kr-crypto` build script will error out, refusing to build on MSVC without the `crt-static` target feature.

The `companion-bundle` workflow will be executed on manual dispatch as well as on every push to main if a file in the package's native code, in a crate of the workspace that the program links, in this command, in the build settings, in the lock files, in the notice that the installers carry, in the reading script or in this workflow itself is modified. `crates/kr-release/tests/companion_bundle_workflow.rs` holds the list of crates to what `cargo tree` says the program is built from.

The workflow first links three small programs on the runner. The first one contains its own copy of the runtime. The second imports the dynamic runtime. The third asks for both of them. It checks that the import read refuses the second, and that linking the third reports `LNK4098`, so that a clean result means something.

It then runs all cases of this command and builds the application and the installers with the environment variable `STATIC_VCRUNTIME` set to `true` (as Tauri sets it) to verify this command overrides it. It verifies that there is no warning with code `LNK4098` (selecting multiple runtimes) in the build log.

It uses `dumpbin /dependents` to get a list of libraries the built executable imports. If one of them is on the deny list (Visual C++ libraries, Universal Runtime, old runtimes, debug runtime, libsodium) or if it is neither a Windows API set nor a file in the system directory, the job fails.

It installs the NSIS installer in a temporary directory (`/S` makes it silent), lists its files, reads the imports of the installed executable the same way, and uninstalls it.

It extracts the MSI installer using the administrative installation option, which doesn't install or register anything, lists its files and reads the imports of the extracted executable the same way.

It never runs the application. It doesn't upload anything.

Building the macOS bundle currently doesn't work with Xcode 27.2 (`ld-27106.1`) and macOS 27.2.1.
Tauri sets the `MACOSX_DEPLOYMENT_TARGET` environment variable to the value of the
`bundle.macOS.minimumSystemVersion` key in the tauri configuration file which is currently set to
14.0. When that's set the linker produces a procedural macro library that can't be loaded by the
system loader when the compiler tries to load it. Running `tauri build` fails with an error like
`dlopen(.../libserde_derive-<hash>.dylib, 0x0005): tried: '...' (mis-aligned LINKEDIT string pool,
fileOffset=0x002CE88C)`. A local build passes with `RUSTFLAGS='-Clink-arg=-Wl,-no_fixup_chains'` in
the environment, but that leaves chained fixups out of all executables the build links and is not a
good idea for a release bundle. A macOS bundle for release needs a workflow job with a pinned
toolchain.

On Windows, with Microsoft's linker, the build links the application manifest into every binary it
makes, the test binaries included. The native dialogs need version 6 of the common controls, and a
binary without the manifest that selects it cannot start.
