# Signing in

You can get everything without an account, by pairing a phone with a code. Using an email address to sign in just means your devices can discover each other without a code.

Signing in never grants access to a computer. Our server only says who is there. Access to something is granted either by your comparing six digits between two of your screens, or by a phone that already has access signing for it.

When the code sent to your email is entered correctly, the new phone or computer is added to your account. It does not gain access to any computers by being listed on the account.

## What you do

### Your first computer and phone

Sign in to both using the same email address. Select Add on the phone. Six digits are displayed on the computer. Select them on the phone. The phone then shows two digits of its own: type them on the computer.

### Another computer

Install KalaReach and sign in. You are notified on your phone. Do the same digit comparison. The computer is then added to the phones that you let in by comparing numbers.

### A new phone

Once you sign in, keep the app running. Your other phones receive a notification saying that a new phone wants to join your account. The one you open shows a card with the new phone's name, six numbers and a large Not me button. The new phone waits by itself right after you sign in. Later, tap Ask your other phone to add this one on its Account page. This card also explains that you can then use the new phone to open terminals on your computers. Tap the number that your new phone shows.

If you did not just sign in on a new phone, tap Not me. You can remove that phone from your account on the next screen. Then change your email password.

Your new phone will then display "You let this phone in on", together with the name of the phone on which you tapped the number. If that was indeed the case, press Done, and your computers will be listed on your new phone. Otherwise, press That wasn't me. All your computers and phones will be signed out of your account, or the phone tells you that they weren't. Change your email password and sign in again.

Nothing from your existing phone is used on the new phone until you press Done, and if you quit the app before that it will prompt you again when you restart it. Tapping the wrong number cancels the prompt, and the phone you used will not allow any new phones to be added for ten minutes. If you don't have a second phone available, run `kr pair` on your computers and compare there, or use the code as described above.

An account takes 20 computers and phones. When it is full, signing in with the code asks whether to sign everything else out and carry on. Somebody who only had your email once, and filled the account, can't keep you out that way.

### Removing

If you remove a phone from another phone, it is removed from your account and your computers. As soon as each signed-in computer learns of this, it disconnects the phone from itself. This happens in a few seconds if the phone that you remove it from can connect to the computer. If not, it can take up to five minutes from when the computer is on and can connect to our server. It closes the phone's connections there, and the phone can't connect again unless it is added again there. Your terminals are unaffected. Your other phones are informed, and on the computer `kr status` will report that your account removed the phone. Where a computer doesn't take the removal, the account page names it, so that you can type `kr remove` there.

For each phone, the app can show the computers that it can get into. Each signed-in computer tells your account which phones it lets in. Once you remove a phone, the app can show the computers that it can still get into, including those that are off or can't be reached. A computer that isn't signed in tells your account nothing. The phone that you remove with still tells it, if that phone can get into it. Otherwise, run `kr remove` there.

Running `kr remove` on the computer is always possible, whether or not it is signed in to your account, and `kr sign-out` on a computer ends whatever your account can do there. `kr uninstall` signs the computer out first, if it can reach our server. If you sign out, the device is removed from your account, but is not removed from devices that it was given access to unless you remove it. A computer that is offline when it signs out may stay listed. Deleting your account erases it from our server. The time of each sign-in mail and a scrambled form of the network that asked for it are kept for a day, without your email address, to limit how many mails go out.

### If you lose a phone

If someone has access to your lost phone and it is unlocked, they may be able to race you to remove a computer from your account, add another phone (using `kr pair` from an existing session), or remove your new phone from your account. Promptly remove your lost phone from your account, then check each of your computers using `kr status` to see the list of phones. Phones that had been let in by the removed phone are unaffected: `kr status` on a computer shows all phones that have access.

Being able to remove a phone remotely has a price: someone with access to your email may be able to impersonate you and remove your phones, which while not giving them any access, may force you to re-add your phone to each computer. `kr sign-out` on a computer stops this.

## What a lying server can do

Someone with your sign-in code can see the same details, remove devices and delete the account. They can also make your phones ask about a new phone, under a name of their choice, and call a new phone that is waiting to be let in.

A lying server can see your email address, your devices' names and keys, and the names and keys of the phones that your signed-in computers let in. It can decline to provide service or information, sign your devices out, or delete your account and show phones and computers that aren't yours, though these are only names until a digit comparison is done, and their digits match nothing of yours. It can block your phones from your computers, delay a removal (so that computers learn of it late or never), or replay a removal against a phone that you added again. It can send your phones a notification in words of its own, which can answer nothing. None of this can get it in, and if you run `kr sign-out` on a computer, it will no longer accept these removals.

When a new phone's card is shown, it calls that phone immediately. Someone with your code can sign in and find out the network address and system version of a phone that opens the card.

It cannot gain access to a computer. All you have to do is to only ever accept digits which are shown on one of your own devices and to only press Done on a new phone if you selected a number on your own phone. If a phone is showing a choice of three numbers then selecting one at random will have a one in three chance of being correct, or one in six for a choice of six numbers.

## The exact steps

`account` is 32 lowercase hex characters generated by the server when the account is created. Each phone and computer generates an Ed25519 key which KalaReach never sends anywhere. The computer's key is a file in `~/.kalareach`, so a backup of your home folder contains it. Keys are represented by 64 lowercase hex characters. Signatures are unpadded base64url which is strictly validated.

### Comparing digits

A connection is initiated by one party to the other, directly over iroh with the protocol name `kalareach-join/1`. This connection is end-to-end encrypted and authenticates both keys. Frames consisting of a `u32` length in big-endian order followed by that number of bytes of JSON are sent on one stream with a maximum of 16 KB.

```
dialler -> other   {"join":"start","account":..,"name":..,"system":..,"commit":..,"check":true}
other -> dialler   {"join":"nonce","nonce":..,"name":..,"system":..,"pairing":..,"check":..}
dialler -> other   {"join":"reveal","nonce":..}
either way         {"join":"yes"}
computer -> phone  {"join":"kept","pairing":..,"name":..}
phone <-> phone    {"join":"give","grants":[..]}
phone -> computer  {"join":"look","account":..}
computer -> phone  {"join":"looked"}
either way         {"join":"no","why":..}
```

`Ka` is the key of the initiating party and `Kb` the key of the responding party as 32 bytes, obtained from the connection, not from any message. `Na` and `Nb` are 32 fresh random bytes each. The 32 ASCII characters of `account` are used when hashing. Nonces and `commit` are unpadded base64url.

```
commit = SHA-256("kalareach-join-1 commit" 0x00 account Ka Kb Na)
digest = SHA-256("kalareach-join-1 number" 0x00 account Ka Kb Na Nb)
digits = the first 8 bytes of digest as a big-endian number, mod 1000000,
         six places with leading zeros
check  = the same of SHA-256("kalareach-join-1 check" 0x00 account Ka Kb Na Nb),
         mod 100, two places
```

1. The dialler sends `start` with `commit`.
2. The receiver ends it unless it is signed in to that `account`, `Ka` differs from `Kb`, and it is waiting for a comparison. It sends `nonce` with `Nb`.
3. The dialler sends `reveal` with `Na`.
4. The receiver ends it unless `commit` is valid for `Na`.
5. Both compute and display the digits.
6. Parties only answer `yes` after their user has confirmed the digits, with the exception of a new phone being added, whose user does not press anything, and which answers `yes` as soon as it receives it from the other party.
7. Neither party stores or gives anything until it has both sent and received `yes`, except that a phone stores a computer, unconfirmed, before it sends `yes` and removes it if the answer is no.

The `check` value confirms the computer's side of a comparison between a computer and a phone. On the phone side, `check` appears when the user has selected the correct number and just before the phone sends `yes`. On the computer side, the user is prompted to enter the value and `yes` is only sent if the value matches `check`. The user only gets one chance to enter the value. If the `start` message doesn't contain `"check":true` (indicating that the app is unable to display the number), the computer immediately aborts the comparison.

The commitment scheme ensures that six digits suffice: without a commitment, the party who sends the last message could repeatedly try different nonces until the two parties display the same value, whereas with a commitment scheme an attacker can make the two parties display the same value only one time in a million.

#### Who answers, and when

A computer only does a digit comparison when you run `kr pair` on it, or `kr sign-in` while no phone can get in yet. It also accepts a `look` or a grant at any time when it is signed in, though a `look` only causes it to contact our server, and a grant only counts as described below. A phone only answers when it is displaying that it is waiting to be let in. It only permits one digit comparison, beginning when it gets `start`, each time it waits, so a person is needed for each attempt. A phone starts a digit comparison only with a device that its user selected, or with a new phone on the account when it asks its user about it. When a phone is waiting to be let in, it only responds to phones that were on the account before it. It ignores phones that signed in later. A digit comparison only lasts until the connection is over or for five minutes, and a yes is never carried over to the next one.

#### One comparison at a time

Comparison is done on the computer one device at a time, so that what is typed there refers to the digits displayed there. Each `kr pair` gets one comparison, which is answered only by input entered on that terminal. A `start` for another account is rejected without consuming anything.

#### What counts as a yes

On a computer the digits are displayed, and the two digits of `check` are typed on the computer's terminal. A habit can't do this: only the phone in this comparison shows them. On a phone the digits are displayed along with two other randomly chosen numbers, and the user taps the correct one. Letting a new phone in, there are five other numbers. If they tap the wrong one, this counts as a no, and the phone doesn't automatically prompt to retry.

#### Names stay away from the digits

Because the remote party can choose its own name, it can choose a name containing a number, so no name is shown together with the digits and no notification is shown by the phone above the digits or the six numbers. The only name shown alongside a number is in the card shown for a new phone, and this is the name the account had for that phone before it was called, at which point no number existed.

#### When a phone adds a computer

The phone dials, and the computer sends the id of the new pairing in `pairing`. The phone stores the details of the computer, marked as unverified, before sending `yes`. When the computer has both, it adds the phone, and sends `kept`.

#### When a phone lets a new phone in

The existing phone calls the new phone and displays the number together with five decoys, and the new phone displays it on its own. The existing phone answers `yes` if its user selects the correct one, and `no` with `wrong` or `declined` otherwise. The new phone answers `yes` only after a `yes`. The existing phone then sends `give` containing grants for the new phone, and considers it to be its own when the new phone replies with a `give`, which is empty. The existing phone takes nothing from that reply. The new phone's computers reach it through the account once Done is tapped. If the wrong number was selected it will not allow any new phones to be added for ten minutes, to prevent someone from guessing the numbers by trying each in turn.

Nothing has been confirmed by the user of the new phone, so it has no way of knowing who added it. Someone with access to your email could sign in and call it while it is waiting to be confirmed and answer `yes`, so it retains whatever it was sent without using it, does not sign anything for the other phone, and prompts its user with "You let this phone in on <name>." Whether they just selected a number on that phone is something only they can know, as the name is no indication. If they press Done it will consider the other phone to be its own, fetch the computers and sign grants for it. That wasn't me immediately discards what the new phone was sent. It also signs all devices out of the account. If it cannot reach our server, it will not sign anything for anyone, offers nothing from the account and will retry while the app is open. If our server answers that this phone was already signed out, the phone says that others may still be signed in: change your email password, sign in and delete the account. It may be a retry that finds this out, so the account page rises with the words and keeps them until you hide them. Pressing Done for a phone which isn't yours would give that phone access to all computers which the new phone has access to.

### Grants

A phone which can access a computer can, with its own signature, grant access to that computer to another phone belonging to the same user.

```
text  = "kalareach-grant-1\n" account "\n" phone "\n" computer "\n" pairing "\n"
        made "\n" phone_name "\n" computer_name
grant = {"account","phone","computer","pairing","made",
         "phone_name","computer_name","signer","sig"}
```

`phone` and `computer` are keys. `signer` is the signing key, and `pairing` is the id of the signer's pairing with the computer. `made` is a decimal number of milliseconds since 1970. Names do not contain line breaks. `sig` is `signer`'s signature of `text` as UTF-8.

The new phone dials the computer and sends `{"join":"vouched","grant":..}`. The computer authorises it and replies `{"join":"kept","pairing":..,"name":..}` only if all of the following are true. It checks items 2 to 6 both before and after contacting our server:

1. It is signed in to `account`, and has just requested removals from our server.
2. `computer` is its own key and `phone` is the key for this connection.
3. `signer` is a phone that can currently access it, under that `pairing`.
4. `sig` is valid.
5. `made` was under 30 days ago, and at most 10 minutes into the future.
6. `phone` isn't on its list of removed keys.

Phones that could already access the computer are notified.

A phone accepts a computer on a `grant` only if `phone` is its own key, `signer` is a phone it has done a numeric comparison with, `computer` is not on its own list of removed keys, and conditions 4 and 5 are true.

Phones issue `grant`s only to phones they have performed a numeric comparison with, for computers they can currently access that are on the account. They are re-issued weekly while this remains the case, so that they become invalid a month after the signing phone no longer wants them to be valid. Our server stores grants and gives each phone those made for it. It cannot generate them.

### Removing a device

```
text    = "kalareach-remove-1\n" account "\n" removed "\n" made
removal = {"account","removed","made","signer","sig","at","by","earlier"}
```

`at` and `by` are lists of `{"computer","pairing"}`. `at` is the pairings that the removal takes, and `by` is the signer's own pairing with each computer that it was in when it made the removal. `earlier` is the keys that signed it before `signer` did: a phone that passes a removal on signs it again and adds the key that it had it from. None of these is signed: a removal only closes a door. `earlier` is only as good as every app and `kr` on the way: one from before it passes a removal on without it, in its own name. A removal of more than 16 KB is taken by nobody.

Each signed-in computer tells the account who can get in: each time it asks for removals, it sends the key, name and pairing id of the latest 100 phones on its list. It asks when it starts, after it has slept, every 5 minutes, when its list changes, when a phone of the account sends `look`, and when a phone on its list connects. It waits at most a second and a half for the answer after a phone connects before it sends the phone anything, and if there is no answer it lets the phone in as usual. It spaces requests five seconds apart after ten in a minute.

A removal that our server lists counts if `sig` is valid, `account` is the computer's, `removed` is not the computer's own key, and the signer may still remove here:

- if `by` names this computer, the signer is on its list under that very pairing
- if not, the computer has never removed the signer's key, or somebody there let it in again before the removal was made
- the same holds for each key in `earlier`

The signer doesn't have to be on the list, so a phone can remove another from a computer that it never got into. With `at`, the computer takes off the entry for `removed` if `at` names its pairing, and takes off one that came in on a grant in any case. A pairing that a person made there since stays. The entry for `removed` is removed if `at` names no pairing with this computer, such as if the computer had not yet announced who was in it, unless a person made the entry more than 10 minutes after the removal. If the key is not on the list at all, the computer bars it all the same, since a grant for it may still be good. Without `at`, which is an older app, the removal counts as if a phone had sent it.

A phone can also forward a removal to a computer it is in. This is accepted if `sig` is valid and `signer` is in its list and still allowed to remove as above. With `at` for this computer, it takes what it would take from the account. Without, it is not acted on if it was before or if it seems older than a pairing by a user on this computer with the removed phone (with 10 minutes clock skew). Grants do not establish pairings, and a removal outranks a grant even if the grant arrives later. If the phone is still on the list afterwards, or the list couldn't be saved, the computer responds that it didn't remove the phone, and the app will continue to indicate that. The line about it stays until a removal takes there, the computer tells the account that the phone is out, or you hide it.

A computer that takes a removal forgets the key, closes its connections, tells the phones that stay, and adds the key to its list of removed keys. `kr remove` and a phone that removes a computer add to that list too. A key on it can't get in with a grant. Only a code or a numeric comparison at that computer takes it off. A computer that is taken off the account hears the removals of that account with the answer, and applies them before it signs out.

A phone asks each computer on the account to look, and forwards the removal to the other computers it is in, until it got a response from all. If a removal names no pairing with a computer, such as if it was created by an older app or if the computer had not yet announced who was in it, then a phone that is in the computer also pushes the removal to the computer itself. It indicates those it didn't get a response from. The pairings reported in `at` are based on the last status the computers provided for the account. A phone processes a removal it signed, or that was signed by a phone it has compared digits with, by deleting the key, not signing for it anymore, and forwarding the removal with its own pairings in `by`. If it is any other signed removal on the account, the phone only ends its own trust in the phone that was removed. It does this only once, so that if the user compares digits with that phone again, the trust is restored. These steps are not performed if the phone has compared digits with that key after the removal was created (with 10 minutes clock skew), so that an old removal does not undo a new comparison. In addition, if the phone was added to the account after the removal, a computer that the account lists as added after the removal will not be removed from that phone, because the computer signed in again. If the phone was there before, the computer will be removed, and the phone will need to be re-added to the computer: the list will only reflect an email sign-in. The timestamps are based on our server time and the time on the phone where the removal took place, so where that phone's clock ran ahead, a new phone can still drop the computer. Phones do not process removals of their own key, because our server signs out a phone when it is removed. A phone does not stop storing the phones it has compared with when the user signs out and back in on the same account, but if it is removed when it is signed in, it drops them. It ignores what a removed phone signed before the user let that phone back in on it.

## What our server keeps

Your email address, the account's random number and the time it was created. The name, public key, device type and addition time for each computer and phone. For each signed-in computer, who can get into it: each phone's key, name and pairing id. Grants and removals. A hash of each sign-in token, and a hash of a sign-in code. Codes are valid for 10 minutes and are removed within about an hour after they expire. A record of code requests and invalid codes is retained for approximately a day, including hashes of the address and network.

We have the ability to restore our database to any point in the last 30 days, and as such, any deletions only become permanent after that point. Additionally, our sign-in email provider retains every email we send, including your email address and sign-in code, for a period of 30 days. The data required by our server to send you notifications is not part of your account, and therefore will persist after deleting your account.

Removals are stored if they apply to a device on the account or a phone listed by a computer on the account. The latest 20 removals of phones and all removals of computers are stored from each phone. They are not overwritten. Removing a device deletes its record, token and grants. Signing a device out does the same. Deleting the account deletes all records for it, and takes the email address off the day's count of sign-in mails.

Pressing That wasn't me on a new phone deletes all devices, tokens, grants and unused sign-in codes for the account. The same happens when somebody signs everything else out of a full account. If you have removed a phone or computer in the last month, the note of that stays on our server along with your email address and the keys of the computers that were signed out, so that it remains removed when you sign in again, also on a computer that was off. Otherwise the account is deleted within about an hour.
