# The companion application on a phone

The iOS and Android builds of `apps/companion` are the same product as the desktop window: one
semantic interface, one design, one set of named commands to the host. What differs is the layout,
the input and what has to survive the operating system taking the process away.

This describes what the product does on a phone, how it is put together and how to run it. Where it
does not do something, the text says so, and those sentences carry as much weight as the rest.

[Chat and Output on the phone](../companion/README.md#chat-and-output-on-the-phone)

## The two halves

| Half | Where | What it does |
| --- | --- | --- |
| The interface | `apps/companion/src/mobile` | The attention inbox, the sessions and hosts lists, the session's conversation and raw terminal, the composer with the terminal keys, the account screen, and the recovery that keeps a draft |
| The native code | `apps/companion/native/ios`, `apps/companion/native/android` | Push reception, the limited preview key, the audio session, the share sheet and the signing rule — all of which run when no interface is running at all |

The generated Tauri projects are committed at `apps/companion/src-tauri/gen/apple` and
`.../gen/android`, so a clean checkout has the project files without regenerating them. They
reference the hand-written native sources by relative path, which is why those sources live outside
the generated directories: `tauri ios init` and `tauri android init` rewrite what is inside them.

### How the Android native sources reach the application

There are two paths into the Android build and they are not the same.

`apps/companion/native/android` is a Gradle module, `:krnative`. `settings.gradle` includes it by
relative path and the application module depends on it. Nothing in it touches an Android class, so
`./gradlew :krnative:test` runs on a developer's machine with no device.

`apps/companion/native/android/android/src/main/java` is not a module. It holds the classes that do
need the framework (the push receiver, the background worker, the keystore reader, the audio session
and the share sheet), and it reaches the application as a source directory of the application
module's own `main` source set, named in `app/build.gradle.kts`.

Two checks hold that second path:

- `app/build.gradle.kts` resolves the directory at configuration time and fails the build, naming
  the path, when it is not a directory.
- `pnpm -C apps/companion android` reads back each package the build asked for, meaning the variant
  and the formats its own arguments name. It fails when one of them is not there, when the
  packager's record beside it belongs to another variant, or when the dex the application loads
  does not define the four classes the system resolves by name: the messaging service, from the
  manifest; the preview worker and the challenge worker, from the requests the receiver enqueues;
  and the platform plugin, which Tauri instantiates by its class name. Those four names survive a
  shrinking build, which may rename or remove a class only other code reaches, and none exists
  unless the module that holds it compiled it.

The application's merged manifest declares what the compiled code needs: the messaging service
against `com.google.firebase.MESSAGING_EVENT`, unexported, and `POST_NOTIFICATIONS` from the
project's own manifest; Firebase's receiver, component discovery and init provider from
`firebase-messaging`; and WorkManager's own services, its boot receiver and its
`androidx.startup.InitializationProvider` entry from `work-runtime`, which is what initialises the
scheduler without an application class. Read it with the command below rather than assuming it.

`tauri android init` regenerates the project in place, and `gen/android` is committed. It leaves
`settings.gradle`, `app/build.gradle.kts` and `app/src/main/AndroidManifest.xml` alone when they
already exist, and it rewrites `buildSrc/src/main/java/.../BuildTask.kt`, which carries the
archive-tool resolution described below. Read `git diff` after an init and restore what it replaced.

`tauri ios build --debug --target aarch64-sim` produces `KalaReach.app` for the iOS Simulator, and
`tauri android build --debug` produces an APK and an AAB.

Two things a build needs to know:

- **The Android toolchain is named, not inferred.** Android 15 and later run with 16 KB memory
  pages and refuse a library linked for 4 KB ones, so `app/build.gradle.kts` names NDK 28, whose
  linker aligns to 16 KB by default. Point `NDK_HOME` at the same one: the Rust half of the build
  reads that variable and Gradle reads the setting.
- **An Android build goes through `pnpm -C apps/companion android`, not the command line tool
  directly.** One dependency builds a C library from source and runs whatever `ar`, `ranlib` and
  `nm` it finds. On a developer's machine those are the host's, the host's archiver produces an
  *empty* archive for this target, and the application then installs and fails at start with an
  undefined symbol and nothing in the build output to explain it.

  That command resolves the toolchain's own tools from `NDK_HOME` before anything runs, refuses by
  name when it cannot find a toolchain, and refuses when a previous run has left an empty archive,
  because the build script that made it does not notice that the tools have changed:

  ```sh
  export NDK_HOME="$ANDROID_HOME/ndk/28.2.13676358"
  pnpm -C apps/companion android --debug --target aarch64

  # If it says an earlier run left an empty archive, remove that build and run it again:
  cargo clean -p libsodium-sys-stable --target aarch64-linux-android
  ```

  A build started from Android Studio goes through Gradle, which sets the same four tools itself.
- **An iOS build writes into `src-tauri/gen/apple/build` and will not write over itself.** A second
  run in the same tree stops at "Directory not empty"; remove that directory first.
- **A release build needs the platform verifier's network configuration to reach a service.**
  Android's check of a certificate's revocation status, in the verifier's Kotlin half, fetches the
  revocation list a certificate authority publishes over plain HTTP. Let's Encrypt, Google Trust
  Services and SSL.com no longer publish OCSP, so the certificates Cloudflare serves for the
  deployed service name a list and nothing else, and a release build, which allows no cleartext
  traffic, was refused the fetch and reported the certificate as revoked (a debug build allows
  cleartext and was unaffected): it could reach no service whose certificate came from such an
  authority. Version 0.2.0 of the verifier's Kotlin half, which goes with version 0.7.1 of the
  crate, merges into the application a network security configuration that permits cleartext only
  to the hosts the library lists, which are the hosts the public authorities publish their
  revocation lists on and include some general web hosts (such as `www.microsoft.com`), and leaves it
  off everywhere else; none of this project's hosts is among them. See
  <https://github.com/rustls/rustls-platform-verifier/issues/221>. The build takes the Kotlin half's
  version from `Cargo.lock` (a lock that holds two versions of the crate that carries it stops the
  build), links exactly that version from the verifier project's Maven archive at one pinned commit,
  which serves that group and no other, and checks the bytes of the file the release build
  resolves against a digest it pins. The configuration takes precedence over the application's own
  cleartext setting, so the development build, which loads its page from a development server over
  plain HTTP, names a configuration of its own that permits cleartext. `scripts/lib/android-network-config.py`
  reads what a package permits, release or development, and `scripts/e2e-android-release.sh` runs a
  minified release build on the emulator.

Installed on a simulator or an emulator, each application opens on the attention inbox and says
there is no host on this device, which is the truth about a phone that has not been paired with
one.

## One bundle, two shells

`src/mobile/entry.tsx` chooses the shell from what the platform says it is. A build that is not on
a phone never renders a line of the mobile shell, and a phone never renders the desktop window's.
The design tokens, the motion tokens, the components and the models are shared, so light, dark,
high contrast, reduced transparency and reduced motion reach the phone without a second
implementation.

An address names where the shell opens: `?tab=attention`, `?tab=account`,
`?session=<session id>`. That is how a notification about one session opens that session.

## The attention inbox

The attention inbox is the primary surface, across every host and every session. It has seven kinds
of item. Two of them are told apart three ways at once (a word, a tone and the sentence
underneath), because one way is never enough. The other five share a tone: an application notice
has the same muted tone as a host that is out of contact, and a decision, a result that is unknown
and results that cannot be read share the warning tone, so only the word and the sentence tell those
apart:

| Kind | What it means |
| --- | --- |
| Waiting for you | A decision the person can take here |
| Did not finish | A command that ended with a failure, an integration that stopped working, or an automation that was paused, by one of its own limits or by a refusal of its definition |
| Result unknown | An action whose result is unknown, so nothing says whether it took effect; it is neither a failure nor a decision |
| Results not read | The host cannot read some of a session's action results, so it cannot tell whether any of them is unknown; it does not mean that none is |
| Ready to review | Finished work waiting to be looked at |
| Out of contact | A host this device cannot reach |
| Application notice | A notice that a program in a session printed, which is never a decision and never shown as the host's |

The row for lost contact has a rule in it. Losing contact with a host says nothing about what that host's
processes are doing, so the row says exactly that and nothing more, is never counted among the
failures, and offers nothing to decide. The row states how long contact has been lost as plain
elapsed time.

A host that answers a visit and refuses is not a lost host. Its row is labelled "Refused", gives the
host's own words and what the person can do about them, and is listed under Everything only. The host
is in contact, so the row is not counted as out of contact, and nothing the host held before it
refused stays listed.

A host this phone owns can also ask its owner devices to confirm one of its own sensitive actions,
or a device it is about to add. Those requests head the tab, above the inbox's own, and count in
the tab's badge. Each shows its description and the time left, and a button named for the phone's
ceremony (Face ID, Touch ID or passcode on an iPhone; fingerprint or face, or screen lock, on an
Android phone). The button asks native code for a review, the system draws the prompt, and nothing
on the page can answer it. A phone with no passcode or screen lock has no ceremony and says so
instead of offering a button.

## Input

- The Camera, photo library, and files items are provided by the platform, and a button opens each
  one through a file input that is already mapped to the correct picker in the webview and hidden
  from assistive technology, so a screen reader sees one button for each item, with the appropriate
  name. `capture` opens the camera; an image filter opens the photo library; no filter opens the
  file browser. The camera is the one source the system can refuse, and a web view says nothing
  when it does: its picker closes with no picture. So the screen asks native code whether the
  application may use the camera, when it opens and when the application comes back to the front,
  and does not offer "Take a photo" once the system asks no more. A camera that closes with no
  picture while the system does not allow it is told the same way. In both cases the screen says
  that KalaReach cannot use the camera and offers "Open Settings", which opens only this
  application's page in the system's settings; a camera that is allowed and closed by the person
  says nothing. Android tells a refusal for good only after a request the plugin made itself, so a
  refusal the web view's own request met shows when the camera closes with no picture. None of this
  is drawn while the picker offers no file: the phone is out of contact with its host, or it does
  not hold `files.upload` and `agent.prompt` there, and the screen says whom to ask. A picked file
  is not held in the screen: the page hands its bytes to native code, up to 64 MiB, and a larger
  file is refused by its name and size before anything is sent. A host takes up to 2 GiB, so the
  phone's bound is the one a person meets. What happens to the file after that is in "Files sent to
  a paired host".
- **The accessory row** carries the keys a software keyboard buries: escape, tab, control, alt, the
  arrows, home, end and the punctuation a shell needs. A modifier has three states (off, held for
  one key, and held) and says which one it is in rather than leaving it to a colour. A tap on a key
  is its press and its release, and leaves the focus where it was.
- **A hardware keyboard** is named the same way as the row, and native code spells both in the
  encoding the program reads, so the row and the keyboard cannot disagree about what Control-C is.
  A chord with the platform's own modifier is left to the platform.
- **The software keyboard** is measured rather than guessed: the difference between the visual and
  the layout viewport is exactly what is covered, and the composer sits above it. While the raw
  terminal controls its program, what the software keyboard types goes to the program: its text as
  text, and its Enter and Backspace as keys. The field holds one invisible character between edits,
  so a Backspace always has something to delete.

## Files sent to a paired host

Over a host the phone is paired with, the application owns an upload from the moment the page hands
it the file. The upload goes on when the screen stops waiting for it, pauses when the connection
ends and resumes on the next one, and is named by a key the page chooses, which is also the file's
identity on the composer. The page reads where each upload stands by asking the application again
while any is going (`uploads_open`, twice a second); it does not hold the bytes or the transfer.

Each file is a card on the composer with its name, its size, one sentence for the state and, while
the host holds part of it, a bar. The sentence is the state; the bar and the border colour say it a
second way, and the bar is a `progressbar` with its value. The states and their words are:

- **Checking with the host**, while the file is read and the host is asked to take it.
- **Sending, 25%**, from the chunks the host has acknowledged.
- **Paused: the host is out of reach. Sending resumes when contact returns.** The bar keeps what
  the host holds. **Resuming at chunk 4 of 12** names the first chunk the host lacks, once the
  connection is back and the application has read what the host holds.
- **Finishing with the host**, while the handle is published.
- **Cancelling**, from a press of Cancel until the host answers, and then **Cancelled. The host
  released 4.2 MB.** with the size from the host's own answer; a cancel the host did not answer has
  no size to show. Cancel keeps its place while it waits and does nothing a second time. If the host
  already holds the file in full, the answer is that the upload is published and kept: the card says
  "This file was already sent in full and the host keeps it: it was not cancelled", and the file goes
  on to the draft.
- **Added to this draft**, once the finished file is bound to the draft the phone keeps for the
  session. A finished file the draft did not take stays on the composer as **Sent in full and kept
  by the host. It was not added to this draft:** with the reason, and **Add again** binds it.

Each refusal says what to do. A host of an earlier build: "update the host". No `files.upload`
right: ask the host's owner. Two uploads open already: wait for one to finish, or cancel one.
A host with no room: wait for other files to finish; the sentence states no totals, because a
phone is not told what other devices hold. A file that changed while it was sent: choose it again.
A draft or session that is gone: the file was not added to it. Any other refusal is shown in the
host's own words.

**After a restart** the application reads the host's record of each kept upload before it does
anything else. A card appears on the session it was for for each one that is still open: one the
host still receives resumes where it stopped, one whose kept copy is gone or changed says it cannot
resume and offers Cancel, one whose reservation was never answered says that, if the host agreed,
it keeps the place for up to 24 hours and then releases it, and one that was published and not added shows
**Add to draft**.

**The draft.** If you attach the first file to the session, the host will create a draft for the session.
**Added to this draft** means the file has been attached to the session draft on the host.
For a prompt with files, **Send** or **Queue**, if available, names the session draft in the
request. These prompts are not
accepted by the current agent connections. On rejection, the agent will not receive the text or
files.

To send only text, use **Remove** or **Clear draft files** on an unsent session draft. Select
**Hide this file** on the remaining uploads that offer it. If the prompt was recorded on the
host before the agent connection rejected it, the draft remains on the host. Tap **Remove**.
If **Review draft files** opens, check the file names and sizes, then tap **Back to draft**.
If it is offered, tap **Remove from phone** in the line above the message field to remove
all the listed files from the message composer on your phone. This will not affect the
record on the computer and your draft message remains on your phone. Once the composer has no files, tap
**Send** if available. If the channel offers only **Queue**, tap **More ways to send**. Tap
**Queue**, if available. This channel accepts text only, and queueing the text does not
guarantee the agent received it.

Before removing the files from the composer, the phone will re-verify the file order and the
draft revision. **Remove from phone** is offered while a prompt that used the draft waits or was
refused, and while a Clear is pending or unconfirmed. It is not offered for a prompt that the host
performed. After the app restarts, a refused prompt no longer offers it; it returns when the host
refuses a Clear. It needs the phone to be in contact with the computer: out of contact it asks you
to reconnect and changes nothing, and it may not be offered at all until contact returns. After it
removes the files, the phone says that the computer keeps its copy and, while a prompt waits, that
the prompt can still run. While a Clear is pending or unconfirmed, it does not say that the computer
keeps its copy: it says that the press sent nothing and that the earlier Clear may have worked, and,
while a prompt waits, that the prompt can still run. If the computer has not yet answered an earlier
prompt that the phone cannot track, or the phone could not save that prompt, it does not remove
the draft: it says that the draft stays on the phone. The press goes on once the computer says that it
performed, refused or rejected the prompt. If the computer leaves the prompt unknown or holds no
record of it, the draft stays on the phone and no press removes it: start a different session. If an older version of the app leaves the files in
place and offers no way to remove them, you can update it or start a different session without
files.

If you do not receive a response to **Send** or **Queue**, you can reopen the session with
the same pairing as long as you still have permission to view the session, upload files and
submit prompts. If available, tap **Check again**. Review all unresolved actions. Wait for the
host to finish processing any earlier message before you retry, send or queue a
prompt. If the check fails, you cannot use that check to submit the draft again.

**Known issue.** If the app closed before it sent the request, the phone did not have an action
ID, or the host never confirmed the result, the original note and files can stay on hold
indefinitely in that session. The hold will not time out. (The phone will not automatically
resend the prompt.) If, after reviewing any pending actions, you are unable to send or queue a
separate message, you can start a new session.

The phone can check the request using an action ID. After you queue a message on Claude Code's
channel, **Queue** can stay disabled in that session. Claude Code will not acknowledge the
message. Restarting the application may leave **Queue** disabled.

If you cannot confirm the outcome and **Review earlier prompt** is available, tap it, then
tap **Write a new message**. Under **New message**, type a different message than the
current draft and every earlier message with an unresolved outcome. Tap **Send new message** to
send a new text-only message. If the channel offers only **Queue**, tap **Queue new message** to
queue a new text-only message. Sending this separate message leaves your
original draft in place.
While you type, the phone can still clear the matching note and files if it verifies that
the host applied the earlier prompt. Tap **Back to draft** to leave without sending. If the new
message contains text, the phone asks **Discard new message?** Tap **Keep editing** to edit the
new text, or tap **Discard** to discard only the unsent new message.

If the result changes while you type, your new text stays in the open sheet. Read the result
and, if available, tap **Review result**. This will not send the new message. Wait while the
host is still processing an earlier message. Then, after reviewing the result, tap
**Send new message** or **Queue new message**, whichever is available, to submit a new text-only
message.

If the session changes while you type, the sheet says where the message would go. Tap **Move new
message here** to send it there. **Send new message** and **Queue new message** stay off until you do.

Before retrying a prompt with files, check the session first. The prompt may run twice.
Tapping **I checked; send anyway** starts a fresh check of the receipt for the original
prompt. Only if this succeeds and confirms the result is still unknown will it submit a new
request for the prompt. If the check fails, the phone cannot quote an earlier receipt
revision to retry the file prompt.

For a prompt with files, when you use **Send** or **Queue**, the phone validates the
session draft ID, draft content revision and file transfer IDs in the file order
displayed. The phone will save the text (`draft_set_text`) against that
revision, then revalidate the files. If any of those actions indicate a conflict
(`DRAFT_CONFLICT`), **Send** or **Queue** will fail. Your phone will only update the file list if
you are still in the session on the same account. Your phone will compare the validated list of
files, and if the files or their order have changed, it will show you the **Check files** view.
Look at the list of file names and sizes. Select **Back to draft** to return to the message
composer.
No prompt is sent when the **Check files** view is closed.

A selection of **Send** or **Queue** can be rejected due to a conflicting revision, even when
the files and their ordering have not changed. If **Check draft files** is available for
selection, tap it to query the file list on the host. This query does not occur when the
session is reopened.

On an unsent draft, tapping **Remove** asks the host to discard the entire session draft. If
the host agrees, the phone removes all the files on that draft from the composer and keeps
your text. The phone will check that the draft ID,
revision and ordered transfer IDs still match what you saw before sending the removal request to
the host.

While the phone adds a file to the draft, if the phone is unable to receive confirmation that the
file was added, the **Remove** button can be replaced with **Clear draft files**. If the phone
cannot confirm the first binding and shows no bound files, use the **Check draft files** option
to check the current list of draft files on the host. This does not start a new discard.

If **Remove** or **Clear draft files** is selected and the reply is not received, the phone
shows **Clear is pending.** The draft cannot be sent or enqueued and no additional files can be
attached, though text can still be entered. Connect to the same host and select
**Check draft files** on the same session, even if there are no files. If Clear is not
confirmed, you can check again later. The check never starts another Clear.

In case the session draft was cleared (and confirmed by the host), the attached files will no
longer appear in the composer and your text will be preserved. Other uploads can remain. If the
same revision and same files and order are confirmed by the phone, then the session draft can
be reused. The phone may still display **An earlier Clear is unconfirmed.** It has only
verified the current file list. It will not know what happened to the previous Clear.

When Clear is rejected on the host due to a revision conflict, the phone queries the current
file list. Even if only the revision was different, the phone can show **Review draft files**.
Returning to the draft while the revision is unknown leaves **Send** and **Queue** unavailable. Check the file
names and sizes. Select the **Clear draft files** button to clear the list of files from the
current draft or the **Back to draft** button to leave them as they are. If the list changes
again, review the new list and select **Clear draft files** again to clear it. If the host is
older, it may need to be updated to be able to review and clear draft files.

Motion is a card arriving from just under the
picker and a bar that follows the chunks; with reduced motion the card appears in place and the bar
jumps.

## The raw terminal

The raw terminal has control mode and view mode, as on the desktop. In control mode the program
inside the terminal owns the touch, exactly as it owns the wheel: a pan control that took a
one-finger drag would make a pager or an editor unusable. Over a program that does not use the
mouse, a drag moves the window in control mode too; every input first returns the window to the live
screen. A pinch zooms in either mode, because nothing on the wire carries a pinch, so zooming takes
nothing from anyone. The text scales with the fingers while they pinch and follows them back if they
reverse; when they lift, the zoom takes the step nearest where they ended, and a pinch that comes
back to where it began changes nothing.

## Coming back

A phone suspends an application, terminates it in the background, changes its network underneath it
and restarts it cold. The draft survives all four. When contact with the host starts, and each time
the application comes to the front, the shell asks the host where each detached draft's conversation
stands, even if the draft is in a different session than the one currently displayed. Each draft is
then offered its rebind. Two rules keep the rest honest.

**A draft is durable; the association is not.** The draft has its own identity and revision, and is
stored on the device. The attachment of the draft to this editor is associated with the connection.
When the connection is lost, the draft is unbound, but is not changed. When the connection is
recovered, the draft may be rebound. If the target of the binding has not changed, the draft will be
rebound. If the draft is empty, or was created before the association with an agent conversation was
known, it will be associated with the current conversation. If the application or binding revision
has changed, this is considered a conflict and will require resolution by the person. If the session
has gone away, the draft is orphaned. In no case is a draft automatically submitted.

Note that contact starting here means that contact has started with a host, and not merely that the
connection has changed. Any time the application comes to the front, even if it never lost
connection, the shell reads each detached draft's session and rebinds the draft if its conversation
has not changed. If a draft is empty, or was created when the device was unaware of any
conversation, it is rebound to whatever the current conversation is. Only drafts which are detached
are offered a rebind. If the host does not know a draft's session, or holds it only as closed, the
draft is orphaned. If a draft's conversation has changed, the draft is marked as conflicted. If the
shell is unable to read for any detached draft, for whatever reason, that draft stays detached until
contact with the host starts again or the application next comes to the front.

**The connection coming back is not an outcome.** A submission in flight when contact was lost is
unresolved until a receipt says otherwise. Queued, sent and applied are three different states and
only a receipt produces the third. The banner after a recovery reports what was kept and what has
no confirmed outcome, and ends by saying that nothing was sent again.

A restart does not lift a hold if the phone saved a receipt that says the host is processing a
prompt. A failed check or an older receipt does not lift the hold. An unanswered **Stop** does
not block messages or file actions.

After a restart, a late receipt that says the host applied a text-only prompt can clear the
note only if its ID, saved revision, text and conversation match. If you edit the note and
change it back to the same words, the phone keeps it, because the edit it sent is not the
edit it holds now.

## A running voice call on Android's lock screen

A call the person started runs under a foreground service, and its notification is the only control within reach while the screen is locked. The notification sits in a channel of its own at default importance with no sound and no vibration, so a phone at its default notification settings shows it on the lock screen. A channel of low importance stays off the lock screen, and a channel's importance cannot be raised after it exists, so the service deletes the channel that earlier releases used when it starts.

The lock screen shows the notification folded: "Voice call running" and what the microphone is doing, such as "Microphone on" or "Microphone muted". It names no session, host or account. Expand shows the controls, and expanding needs no unlock either.

- **Mute** and **Stop** work with no unlock, because they only take something away from the call.
- **Unmute** asks for the unlock, because it opens the microphone again. From Android 12 (API 31) the platform holds the action until the person unlocks the phone. The service also refuses an Unmute while the phone is locked on every release, whoever sends it: an enabled notification listener can send the same action, and the platform asks nothing of it.
- The application supports Android 10 (API 29) and later. On Android 10 and 11 the platform cannot hold a single action, so while the phone is locked the notification offers no Unmute and the service refuses one that arrives. The person unlocks the phone and uses the notification in the shade.

A muted call says so wherever it is shown. The call's own screen reads "Microphone muted" and offers "Unmute microphone", as it does on iOS, and the notification says the same, because both read the call's capture state. That state says the microphone is muted before it asks about the recorder, which stops with the muted track. A system reason (another application holding the microphone, a route change) is still said first. A recorder that fails during the mute shows as unavailable only after the unmute, and the call never reads as capturing in the meantime.

From Android 14 the person can dismiss the notification of a running call on an unlocked phone, and a locked phone then shows no controls until something posts it again. The service posts the notification again when the person dismisses it. A locked phone does not let the person dismiss it.

The person's own notification settings for the application have the last word on whether it shows on the lock screen. `scripts/e2e-voice-call-device.sh android lock-screen` runs a call on the Android 16 emulator. It presses Mute microphone and Unmute microphone on the call's own screen, swipes the notification away in the shade, then locks the emulator, reads the notification from the system's records and presses Mute, Unmute and Stop on the lock screen.

## Targets, type and motion

- Every control is at least 44 points on iOS and 48 density-independent pixels on Android, in both
  dimensions.
- **Text follows the person's text size**, from the smallest setting to the largest accessibility
  size. Spacing is in `rem` up to a cap, so the layout grows with the text until growing would take
  the screen from its text. On Android, the web view multiplies the size of the root element by the
  font scale factor, and the system restarts the activity when the font scale changes, which reloads
  the page at the new size. The activity does not take the change itself, because its web view would
  then keep the old size. On iOS, the web view does not change the size of the root element, which
  stays at 16px. The page reads the size of an element set in `-apple-system-body`, a font keyword
  WebKit ties to Dynamic Type, and multiplies the root by its ratio to the size at the default
  setting, as `--text-scale`. That follows a change made while the application runs. Sizes on iOS
  reach three times the base size, so there the two bars and the spacing scale stop growing at one
  and a half times it, and the terminal grid at twice it. The spacing is one scale for every screen:
  the gutters of a tab, the insets of a card or a row, and the gaps between them. Without that cap,
  the gutters and the insets of a row take up nearly two thirds of the width of a screen 320 points
  wide at the largest text size, and the words of the row break inside themselves. Text is what the
  user is asking to grow, and the platform layout margins don't grow. On every tab of a screen 320
  points wide, the text of a card or a row keeps more than half of the width at every text size. A
  pill that lies over the content, such as the one that tells of a new invitation, is sized as the
  bars are, and a control that focus moves to is brought into view clear of it.
- **An entry in an agent's history is named in words**, such as "Conversation started" or "Tool
  finished", and never by its identifier. A kind this build does not know is called "Update from the
  agent", and its identifier stays on the entry as data.
- Every edge that can be under a notch, a home indicator or a rounded corner is padded by the
  platform's safe-area inset.
- Transitions take 120 to 200 ms; navigation does not animate at all, and neither does streamed text
  or a repeated key.
- A sheet is dragged one to one with the finger, decides on the velocity at release, and can be
  caught and reversed mid-flight. With reduced motion nothing moves by itself: it cross-fades in
  and out, follows the finger during a drag without stretching past its edge, and goes back at
  once when let go short of a dismissal. A message in passing is drawn inside a sheet while one is
  open, in a row of its own beside the body, so a keyboard and a screen reader reach it with the
  sheet. If no sheet is open on the phone, the message is drawn above the tab bar and above a
  software keyboard, whichever reaches higher. The message is displayed for 4.2 seconds, or 8
  seconds if it offers something to do, or 0.3 seconds for each word where that is longer, but at
  most 20 seconds. A pointer on it or focus in it holds it. A screen reader is told its words once,
  in the region of the sheet or the screen the message first appears in, and again when they change
  or the message says them anew.

## Push, keys and audio, with no interface running

The iOS Notification Service Extension and the Android messaging service are started by the system,
with no application and no JavaScript context anywhere. Each makes one decision, which has its own
tests; neither is connected to a registration with the gateway. A push message carries only strings,
so both read the sealed preview as the JSON text the gateway puts under `preview`. Both make the same
decision in the same order.

On iOS the extension shows the generic alert the payload carried unless a preview was opened. On
Android the receiver shows the notification itself where the payload alone decides the content; a
message that needs the host, or that would run past the callback's budget, goes to the scheduler, whose
worker makes the same decision and shows the same notification. A message that carries a sealed
preview has its generic alert posted before the preview is opened, and a preview that opens replaces
it in place, under the same tag and without sounding again, unless the person has tapped or dismissed
the alert meanwhile: opening runs native code, and a process the system ends in the middle of it
leaves the alert and not nothing. The decision itself, in both places, is:

1. A message with no preview shows the generic alert the host chose.
2. A preview this build cannot read, or one whose lifetime has run out, or one addressed to a key
   this device does not hold, shows the generic alert, and none of them touches the keychain.
3. A device that has not been unlocked since it started shows the generic alert, whichever of the
   two keys it was reading.
4. A preview from a host this device holds no key for shows the generic alert (`sender_unknown`).
5. A preview that does not open shows the generic alert. It opens only if its routing matches what
   the seal authenticated, its two key identifiers name the keys that opened it, it has not
   expired, and the alert it repeats is the one the message is shown with.
6. A preview that opens to no text shows the generic alert (`empty_preview`).
7. Only text from a live envelope that this device's seed opened, sealed by a host this device holds
   a key for, replaces the alert.

The receivers hold the keys that open a preview and nothing else: this device's preview seed, under
the identifier of its public half, and the public key of each paired host whose previews are on,
under the identifier its previews name it by. The application hands them over as one set, with the
`pushPreviewKeys` command, whenever the record or the paired hosts change, and the store is made
equal to the set: a host whose previews are turned off or that the person forgot is out of it, and
the seed stays only while a host that may use it does. On iOS they are Keychain items in the access
group the extension is entitled to, readable after the first unlock; the device authorisation key is
in this application's own group, which is listed first so that a write naming no group cannot land
in the shared one. Both groups carry the team prefix the build resolves, and a build that states
none refuses to read or write rather than searching its own default group. On Android the set is one
item in a directory of its own, wrapped by the hardware-backed keystore.

A receiver can be opening a preview when the person turns previews off, and the preview is not shown
then. On Android the receiver decides under a lock that a change of the keys also takes: the change
waits until the receivers that are deciding have posted, and one that starts after it reads the keys
as they are. On iOS the extension reads the host's key again after the preview has opened, and a key
that has gone leaves the generic alert (`sender_unknown`).

The opening is one Rust function, `companion-preview`, so a sealed preview is read in one place. On
Android the application's library carries it and the receiver calls it through JNI. On iOS the
extension links it as a static library of its own, built for the extension's platform by a build
phase, so the extension carries that function and what it depends on and not the application's
archive. Neither receiver nor the background worker can sign anything; signing needs the
application's own authentication, and they have none.

Android hands work on rather than attempting it: anything that needs the host, or that would run
past the message callback's budget, goes to the platform's scheduler, which runs it when the device
allows and retries it if it is interrupted.

## Running it

```sh
# The models, the surfaces and the accessibility rules that can be proved without a device.
pnpm -C apps/companion test:mobile

# The companion's Rust and every crate of this workspace it links, linted for an Android target
# (default aarch64-linux-android) with warnings refused, which is what core-ci's android job runs
# for each of the four. It compiles the C library with the NDK that `NDK_HOME` (or
# `ANDROID_NDK_HOME`) names and links nothing, so any recent NDK will do.
scripts/check-android.sh [<target>]

# The packaged applications.
pnpm -C apps/companion android --debug --target aarch64
pnpm -C apps/companion ios build --debug --target aarch64-sim

# Both simulators, with a screenshot for each screen a requirement needs.
scripts/e2e-mobile.sh              # both
scripts/e2e-mobile.sh ios
scripts/e2e-mobile.sh android

# The stores on an Android emulator: the drafts, the pairing records, the kept answers, and the lock
# between two processes. It runs inside the device lease and takes the packaged application.
apps/companion/e2e/android-stores.sh path/to/app-universal-debug.apk

# The page's text at each Dynamic Type size on the iOS Simulator, and at each font scale on the
# Android emulator, with the setting changed while the application is open.
pnpm -C apps/companion build:harness
apps/companion/e2e/system-text-size.sh
apps/companion/e2e/system-text-size-android.sh path/to/the/harness/app-universal-debug.apk

# The native decisions, on their own, without the application.
cd apps/companion/src-tauri/gen/apple && xcodebuild test \
  -project companion-tauri.xcodeproj -scheme KalaReachNativeTests \
  -sdk iphonesimulator -destination 'platform=iOS Simulator,name=iPhone 17 Pro'
cd apps/companion/src-tauri/gen/android && ./gradlew :krnative:test

# The same tests through the scripts the conformance report runs. They leave what the tool wrote
# where `--results` says and take the tool's own arguments after `--`. The Android script also runs
# in a checkout that has not packaged the application, which has neither of the Gradle files Tauri's
# build writes and the Gradle command above needs; it writes them as comments and removes them again.
scripts/android-unit-tests.sh
scripts/ios-unit-tests.sh

# The unit tests of the Swift package under native/platform/ios/Session, which holds the sign-in
# session's rules, the call link and the QR reader. They run on the Mac itself, with no simulator,
# and the script writes only to a --results path that does not exist yet.
scripts/ios-session-tests.sh

# The hand-written Android tree, compiled by the application module. A syntax error anywhere
# under native/android/android/ fails this.
cd apps/companion/src-tauri/gen/android && ./gradlew :app:compileUniversalDebugKotlin

# What the packaged application actually carries. It reads the class definitions out of the dex
# files the application loads -- an APK's root classes*.dex, an AAB's base/dex/classes*.dex -- and
# names anything missing; `--list` prints the whole hand-written half of whatever it is given.
# It also reads the native libraries the package holds (`lib/<abi>/*.so` in an APK,
# `base/lib/<abi>/*.so` in an AAB) for the Java classes they find by name, in their type
# descriptors and in their NUL-ended strings, and fails when the dex does not define one of them
# under that name. It fails as well when a native method of a class that a library exports natives
# for has no `Java_` symbol, spelled exactly as the runtime looks it up, among the libraries of every
# ABI that carries one of those libraries (a matching symbol in any library of that ABI is accepted),
# and when one ABI carries a library that another lacks. A class whose
# natives a library exports in part and registers in part therefore fails, and nothing overrides
# that. What the check cannot read in full is a failure and never "nothing found": an archive that
# ends inside a member, gives it another size or gives the CRC-32 of other bytes, a library whose
# header or symbol table is cut or does not add up, and a dex file with an offset, number or count
# past its end or outside its data section. It does not read a dex file's call-site and method-handle
# tables, and a dex file whose map list names either is a failure as well. It needs Node 22.2.0 or
# newer, for the CRC-32. A minified build removes or renames a class that only native code reaches,
# and the runtime then aborts the application when the library asks for it, so only a minified
# package shows this. The classes of the media library are kept whole by
# `src-tauri/gen/android/app/proguard-rules.pro`.
# For a minified package at `apk/<flavour>/<profile>/<file>` or `bundle/<variant>/<file>` under
# `app/build/outputs` (a package anywhere else, at another depth under it too, has no known variant,
# and this step is left out) the check also reads the merged rules the minifier wrote
# (`app/build/outputs/mapping/<variant>/configuration.txt`) and fails when they do not name
# `proguard-tauri.pro` and `proguard-wry.pro`. The Rust build writes those two files, and they keep
# the classes the Rust library calls by names it builds as it runs, which the check of the libraries
# cannot see. The release variant is always minified. A debug build is when `KR_MINIFY_DEBUG=1`
# asks for it; an empty value counts as unset, and the Gradle project stops on any other value.
# `pnpm -C apps/companion android` and `pnpm -C apps/companion ios build` run each build in a
# temporary directory of its own, given by an absolute path, since the command line tool shares the
# build's options with Gradle and Xcode through a file there named for the application
# (`to.kala.reach-server-addr`), which two builds at once on a machine would cross. The iOS command
# runs the build only, and refuses `--open`, which starts Xcode.app with its own directory. The
# Android command checks the packages that build asked for, and core-ci's
# `android-app` job builds the release variant, which is minified, besides the debug one. Given no
# path, this reads every APK and AAB under app/build/outputs, whichever build left them.
pnpm -C apps/companion android:classes
pnpm -C apps/companion android:classes --list
pnpm -C apps/companion android:classes path/to/app-universal-debug.apk

# The check's own answers, on archives and output directories built for the purpose: an
# application dex, a dex in an asset or an optional feature, a class named but not defined,
# archive comments shaped like the end-of-directory record, a package missing one class, a dex
# layout it does not read, which packages each form of the build command is checked against, and
# what a package's native libraries find by name: a class its dex lacks, names that are no class,
# a native method of a bound class that no library exports (or exports in the wrong case), a library
# that one ABI lacks, which libraries are read, members, libraries and dex files that are cut short
# or hold an offset past their end, and the merged rules of a minified build.
pnpm -C apps/companion test:android-classes

# The iOS application's privacy manifests, held to the built bundle. The script builds the release
# application for the Simulator (a debug build links code the release drops) and reads every Mach-O
# file in it for the categories of required reason API Apple lists; the check fails when a binary
# uses a category its bundle's manifest does not declare, or the application's manifest declares one
# its executable does not use. `docs/releases/app-store-privacy.md` ties the manifest to the code.
# The test builds small binaries for the Simulator and holds the check to what they use.
scripts/ios-privacy-manifest.sh
pnpm -C apps/companion privacy-manifest path/to/KalaReach.app
pnpm -C apps/companion test:privacy-manifest

# The manifest the packaged application was built from.
cat apps/companion/src-tauri/gen/android/app/build/intermediates/packaged_manifests/\
universalDebug/processUniversalDebugManifestForPackage/AndroidManifest.xml

# The native library's own cases, run on a device that is already running: the crate `kr-crypto`
# builds libsodium from source for each target, and these build its tests for the device's
# architecture and run them there. Android takes the serial of an emulator (x86_64-linux-android by
# default; KR_ANDROID_TARGET names another the device runs) and iOS a booted simulator's identifier.
# Neither takes a device it is not given: the first one listed may be someone else's.
scripts/native-library-tests.sh android --serial <serial>
scripts/native-library-tests.sh ios --udid <simulator identifier>

# The debug application installed on a running device, started, and looked at; each script waits
# for conditions, not for a time, and saves a screenshot.
scripts/android-app-launch.sh path/to/app-universal-debug.apk screenshot.png --serial <serial>
scripts/ios-app-launch.sh path/to/KalaReach.app <simulator identifier> screenshot.png
```

`scripts/android-app-launch.sh` first waits for a quiet device, before it installs the application
and again before it starts it. A device is quiet when its low-memory killer has ended no process for
20 seconds by the device's own clock and at least 1536 MiB of memory are available to the system.
The script must also have seen the device's log for those 20 seconds: each look reads the log back
to the time of the look before it, and a look whose log begins later starts the count again at the
log's first line, so a kill that left the log unseen never counts as quiet. The device's own
programs fill its memory as they start after the boot and after an install, and the killer then
ends the application along with them. The output gives the figures of the last full look, and a
device that is not quiet by the deadline fails the run with those figures. The script then checks
that the application installs and its main activity starts; that its process has native code of the
package mapped (the Rust library, which the package stores uncompressed and the system maps from the
package); that the web view lists the interface's own document, titled `KalaReach` and served by the
application's own protocol (`tauri.localhost`); that the document's root holds what the interface
drew and the page has text on it, which it asks the web view over its debugging protocol; that the
screen shows the page, and keeps the frame it found to show it as the screenshot; and that the log
holds no fatal exception or signal for the application's process and the process is still the one
that started. Once the application has a process, every wait ends when that process is found gone,
and not at the deadline, and says how it ended from the device's log: a crash, or a device short of
memory, whose low-memory killer ends the web view's renderer (which ends the application with it) or
the application itself.

`scripts/ios-app-launch.sh` checks that the built application defines the Swift plugin's entry
point (`init_plugin_companion_platform`); that the application runs in the simulator and that a web
content process which was not there before the launch is running; that the screen shows the page and
that the system's text recognition reads the labels of the first launch's first page off it; and
that the system wrote no crash report for the application in that simulator.

Both scripts uninstall a copy of the application that is already on the device before they install
it, with its data, and again when they end.

The `android-app` and `ios` jobs of the landing workflow build the debug application and then run
the library's cases and the matching script on the hosted runner: in an x86_64 Android emulator
(Android 16 with Google Play and 16 KB pages, with 4 GB of memory) and in an arm64 iPhone
simulator. They keep the screenshots with the run's evidence (`test-evidence-android`,
`test-evidence-ios`), and the `ios` job builds with no signing identity, certificate or profile.
The `android-app` job also runs the Kotlin unit tests (`scripts/android-unit-tests.sh`) on the
runner's JDK and keeps their JUnit files in `test-evidence-android`.
The `android` job and the `ios` job compile and lint the phone's other architectures and do not
run them; the emulator exercises libsodium's x86_64 code paths.

`apps/companion/e2e/` takes the path of each screenshot from `e2e/evidence.ts`, which puts it under
`companion-screenshots` in the directory `KR_TEST_ARTIFACTS_DIR` names. `scripts/check-test-evidence.sh`
fails a run that kept none there or left one named `kr-*.png` in the temporary directory.

`scripts/e2e-mobile.sh` never starts a simulator or an emulator that is already running, stops only
what it started, and changes a device's settings only on one it started itself. A platform that is
not available exits 3 and says so rather than exiting 0. It opens each screen and photographs it; it
does not assert what is on the screen, drive typing, rotate a device or exercise suspension.
Screenshots go to `/tmp`; everything else goes to
the directory `KR_TEST_ARTIFACTS_DIR` names. `KR_IOS_DEVICE` chooses the simulator.

Every script that starts an Android emulator takes the virtual device from `scripts/lib/android-avd.sh`:
`KalaReach_API_36_Play` (API 36 with Google Play, 16 KB pages and a 16 GB data partition) and no other,
except the one run that sends through a real provider, which takes a copy made for it alone,
`KalaReach_API_36_Play_Push` (`kr_android_push_avd`), and never the shared one. A
`KR_ANDROID_AVD` that names another device is refused, and a script does not fall back to another device.
When the emulator does not list the device, the script says so by name, starts nothing and reports the
platform as not available, and `scripts/e2e-mobile.sh` uses an emulator that is already running only when it
is that device. Other virtual devices on the machine belong to other work, and no script starts, installs
into, wipes or changes one. A script that starts the emulator on a serial of its own also asks the device on
that serial for its name once it has booted, and installs into, changes, drives or stops nothing unless that is
the device, since a device that took the serial first is someone else's. `scripts/e2e-pairing-device.sh` starts
no emulator while the port of the emulator's controller is taken, since its driver moves the camera through it.

## Files and locks on Android

All the stores used in the application write into the application's directory. For example the drafts and the device that owns them, the answers kept for a host, the attempts kept for a share's actions, and the pairing records with their attempt budget. Android differs from a desktop in three ways that matter there, and each has one rule.

On other Unix systems a new file gets its first name with a hard link, but on Android it gets it with a rename that fails if the name is taken. The reason is Android's security policy, which prohibits hard linking in the application's directory. The rename uses `renameat2` with the `RENAME_NOREPLACE` flag, which is allowed by Android's syscall filter starting with Android 10 and is supported by the filesystems (ext4 and f2fs) used in the application's directory. If the filesystem does not support the flag it will indicate that, in which case the stores will indicate the same. On Windows the rename also does not replace an existing file. `kr_flush::publish_without_replacing` is the one place that chooses.

The locking of stores, done in `kr_flush::lock`, calls `flock` on all Unix systems, because the standard library's file locking indicates it is unsupported on Android. On Windows it uses that operating system's method of locking. Its purpose is to prevent multiple processes from writing to the same store at the same time, but it also prevents the same from happening in multiple threads.

If a store makes the names on the way down to its directory durable, the store will pass over a directory that belongs to a different account and that the application may not write to, whatever went wrong when it tried to flush it, because the application made no name in it. On Android, `/` and `/data` are such directories, which the application can reach through but not open. A directory that the application owns, or to which it has write permission, is never passed over. The rule is the same on every Unix system; on Windows it is a directory the account may not add to.

The pairing records keep the device's keys in the application's one secure store, the same one the account uses, which on Android is files protected by Keystore.

The script `scripts/check-android.sh` checks that the Rust code used for Android in the companion does not use the standard library's file lock, or a hard link made through the standard library, tokio or rustix. The script `apps/companion/e2e/android-stores.sh` runs the stores that need no host in an Android emulator.

## Checking it on an iPhone

Some of what the application promises needs a real phone: push through the platform's service, audio
that carries on under a locked screen, a software keyboard, a turn of the phone and the system's own
pickers. The device checks cover those. They are a debug build of the application, a UI-test runner
that drives the installed application by its identifier, and `scripts/device-ios.sh`, which builds
both, runs one session at a time and removes everything afterwards.

The debug build holds a few hooks for the tests: a count and a sweep of the keychain, the push and
audio checks, and a picture that the application draws of its own windows. None of it is in a
release build, which `pnpm -C apps/companion debug-code <KalaReach.app>` shows by reading every
executable in the bundle and reporting any of it that it finds. The Firebase configuration belongs
to the account that owns the project and is not in the repository. A build copies it from the file
that the build setting `KR_GOOGLE_SERVICE_INFO` names, so a debug build without it leaves Firebase
alone and a release build without it fails.

Xcode finds a signing identity only in the keychains on the user's search list, so the script signs
by hand and an identity kept in a keychain of its own never has to stay on that list. To that effect
the script will first generate a `Local.xcconfig` file (ignored by the repo, loaded by
`Build.xcconfig` ) with the team prefix and the path to the Firebase configuration, then build the
app with signing off, and finally sign the libraries, the app extension, and the app itself by
calling `scripts/sign-ios.mjs` with the corresponding provisioning profile and entitlements (from
the corresponding source file). The signing identity is referenced by its SHA1 , and not by name,
because the name can be ambiguous (when there are multiple keychains). The keychain goes on the end
of the search list only while the signing commands run, and the script puts the list back as it was
and locks the keychain afterwards. The script will then verify the signature of the result (using
`codesign --verify --strict` ), as well as the entitlements (against the profile) and IDs. If Xcode
is to be used for signing instead, in a build made by hand, set the values of `KR_SIGN_STYLE` ,
`KR_SIGN_IDENTITY` , `KR_SIGN_FLAGS` , `KR_APP_PROFILE` , `KR_EXTENSION_PROFILE` , and
`KR_RUNNER_PROFILE` in the file `Local.xcconfig`, which every build the script makes overwrites
(note that the paths must be full, because Xcode build settings do not expand `~` ). Note that the
environment variables cannot be used to set Xcode build settings, because the call to `xcodebuild`
is done by `tauri ios build` .

The script takes its choices from the environment, and its header lists them: the phone's UDID, the
device lease, the SHA-1 of the signing certificate, the UUIDs of the three provisioning profiles,
the signing keychain and the file that holds its password, and the Firebase configuration.

```sh
# The applications and the test runner, built with signing off and signed by hand. The script's own
# header lists the variables it needs, among them KR_DEVICE and KR_DEVICE_LEASE.
apps/companion/scripts/device-ios.sh build-app                           # for s0 and s1
apps/companion/scripts/device-ios.sh build-app --no-firebase             # for s3a, s3b and s4
apps/companion/scripts/device-ios.sh build-app --harness --no-firebase   # for s2a and s2b
apps/companion/scripts/device-ios.sh build-tests

# One session, then the clean-up for a session that was stopped before its own.
apps/companion/scripts/device-ios.sh session s1
apps/companion/scripts/device-ios.sh cleanup
```

A session runs under the device lease of whoever starts it. It installs the application and the
runner, counts what the application's two keychain groups hold and stops if they are not empty, runs
the tests, deletes anything the application put in those groups, and uninstalls both. If a session
is killed, `cleanup` does the same from the record the session left. The sessions are:

- `s0` proves what the other sessions rely on: that the lines the tests say reach the script while
  they run, that pressing Home keeps the phone awake for as long as a push leg waits, that a failing
  test leaves no picture or recording in its result, and that the application's own picture of
  itself comes out of its container. It also checks the keychain boundary, brings up the
  notification prompt with Firebase started, and sends the application to the background and back.
- `s1` : send a Firebase notification to the app's registration token, when the app is terminated,
  and again when the app is suspended in the background
- `s2a` uses the harness build, whose page is the phone shell on a scripted host, with a person at
  the phone, to check recovery after a suspension and a restart, the keyboard, rotation and safe
  areas, and the file pickers and camera.
- `s2b` : test, with the same build, accessibility audit (target sizes and text size)
- `s3a` and `s3b` : audio check (first with denied microphone permission, then with allowed
  permission and routing and counting the changes)
- `s4` : audio check (with human assistance to lock and unlock the phone)

The runner reads nothing of the phone except the application's own screens, the title of an alert
that interrupts a test, to tell whether the alert is the application's, the answer button of a
prompt whose title names the application, and the Cancel button of a system picker, found by its
identifier. It takes no screenshot: the application draws its own windows, which cannot hold
anything else, into its container, and the script copies the files out. Dynamic Type comes from a
launch argument, the colour mode from the debug build's own switch and the turn of the phone from
the test, so no setting of the phone is touched.

## The boundary on a phone

The boundary on a phone is the same one the desktop window has, with one addition.
`capabilities/mobile.json` grants the file picker and nothing else, applies to iOS and Android only,
and is held to that by `src-tauri/tests/boundary.rs`. There is no shell, no filesystem path, no
general HTTP request, and the page may listen for an event without being able to emit one. The
interface is bundled: no mobile build loads its own code from the managed service.

The account screen offers signing in and shows usage. Signing in hands the passkey ceremony to the
system browser on `reach.kala.to`: iOS's authentication session (an HTTPS callback from iOS 17.4, a
private-use `to.kala.reach:` callback before it), or Android's Auth Tab, with a Custom Tab and a
verified link where the default browser has no Auth Tab. The page asks the backend to sign in and is
told where the device stands; the address the browser opens, its code and the tokens stay in the
backend, and the tokens are kept in the device's secure store (the protected keychain in the
application's own group on iOS, files sealed under a Keystore key on Android). The screen carries
no payment form, no embedded checkout and no control whose purpose is to send a person somewhere to
buy something, and the mobile tests read the rendered screen and fail on any of them. Local
operation needs no account, and the screen says so; what "everything local works" means on a phone
is settled by the host connection, which is the packaging work above.
