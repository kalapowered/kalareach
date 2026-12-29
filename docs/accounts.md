# Signing in

Nobody needs an account: pairing a phone with a code gives everything. Signing in with your email address does one thing. Your computers and phones find each other without a code.

Signing in never gets anybody into a computer. Our server only says who is there. Something is let in after you compared six digits on two screens of yours, or when a phone that you let in that way signs for it.

## What you do

**Your first computer and phone.** Sign in on both with the same address. Tap Add on the phone. The computer shows six digits. Tap them on the phone and type `y` on the computer.

**Another computer.** Install KalaReach on it and sign in. Your phone tells you. Compare the digits the same way. Your other phones get the computer by themselves.

**A new phone.** Sign in on it. On a phone that you already use, say that the new one is yours. Both phones show three numbers. Tap the one that is on both, on both phones. The new phone gets your computers. With no other phone, type `kr pair` at each computer and compare there, or use the code as before.

**Removing.** Removing a phone or a computer takes it off your account and off your other devices. A computer that is off hears of it when it is next on. Signing out takes one device off your account, and what it was let into stays until you remove it. Deleting the account deletes what our server has of it. `kr remove` on a computer always works, with or without an account.

## What a lying server can do

The same goes for somebody who has your sign-in code.

They can read your address and the names and keys of your devices, refuse to work, hide things, sign your devices out, delete the account, and show computers and phones that aren't yours. Those are only names until somebody compares digits, and theirs match nothing that you hold.

They can't get into a computer. So there is one rule for you: say yes only to digits that you see on a device of your own.

## The exact steps

`account` is 32 lowercase hex characters that the server picks when the account is made. Every computer and phone has an Ed25519 key that it made itself and that never leaves it. Keys are written as 64 lowercase hex characters. Signatures are base64url without padding, checked strictly.

### Comparing digits

One side dials the other, directly over iroh with the protocol name `kalareach-join/1`. The connection is encrypted end to end and proves both keys. One stream carries frames: a big-endian `u32` length, then that much JSON, at most 16 KB.

```
dialler -> other   {"join":"start","account":..,"name":..,"system":..,"commit":..}
other -> dialler   {"join":"nonce","nonce":..,"name":..,"system":..,"pairing":..}
dialler -> other   {"join":"reveal","nonce":..}
either way         {"join":"yes"}
computer -> phone  {"join":"kept"}
phone <-> phone    {"join":"give","grants":[..]}
either way         {"join":"no","why":..}
```

`Ka` is the 32-byte key of the side that dialled and `Kb` of the side that answered, both taken from the connection and never from a message. `Na` and `Nb` are 32 fresh random bytes. `account` goes into the hashes as its 32 ASCII characters. Nonces and `commit` travel as base64url without padding.

```
commit = SHA-256("kalareach-join-1 commit" 0x00 account Ka Kb Na)
digest = SHA-256("kalareach-join-1 number" 0x00 account Ka Kb Na Nb)
digits = the first 8 bytes of digest as a big-endian number, mod 1000000,
         six places with leading zeros
```

1. The dialler sends `start` with `commit`.
2. The other side ends it unless it is signed in to that `account`, `Ka` differs from `Kb`, and it is waiting for a comparison. It sends `nonce` with `Nb`.
3. The dialler sends `reveal` with `Na`.
4. The other side ends it unless `commit` matches `Na`.
5. Both work out the digits and show them.
6. A side sends `yes` only after its own person said yes to these digits.
7. A side keeps or gives nothing before it has both its own `yes` and the other's.

The commitment is what makes six digits enough. Without it, whoever speaks last could try nonces until both sides show the same. With it, somebody in the middle gets matching digits once in a million tries.

**Who answers, and when.** A computer answers only while `kr sign-in` or `kr pair` runs. A phone answers only while it shows that it waits to be let in. Each time it waits, it takes one comparison, counted when `start` arrives, so every try needs a person again. A phone dials only what its person picked. A comparison ends with its connection or after five minutes, and a yes never carries over to another.

**What a yes is.** A computer prints the digits and takes `y` at its own terminal. A phone shows the digits among two random numbers, and the person taps the right one. A wrong tap is a no.

**A phone adding a computer.** The phone dials. The computer puts the id that the pairing will have in `pairing`. The phone writes the computer down, marked as not yet sure, before it sends `yes`. The computer adds the phone once it has both, and sends `kept`.

**A phone letting a new phone in.** The phone that is already in dials the new one. After both `yes`, each sends `give` with its grants for the other. From then on each counts the other as its own phone.

### Grants

A phone that can get into a computer may say, over its own signature, that another phone of the same person may get into that computer too.

```
text  = "kalareach-grant-1\n" account "\n" phone "\n" computer "\n" pairing "\n"
        made "\n" phone_name "\n" computer_name
grant = {"account","phone","computer","pairing","made",
         "phone_name","computer_name","signer","sig"}
```

`phone` and `computer` are keys. `signer` is the key that signs, and `pairing` is the id of the signer's pairing with that computer. `made` is milliseconds since 1970, in decimal. Names have no line breaks. `sig` is `signer`'s signature over `text` as UTF-8.

The new phone dials the computer and sends `{"join":"vouched","grant":..}`. The computer lets it in and answers `{"join":"kept","pairing":..,"name":..}` only if all of this holds:

1. It is signed in to `account`, and has just asked our server for removals.
2. `computer` is its own key and `phone` is the key of this connection.
3. `signer` is a phone that may get in now, under that `pairing`.
4. `sig` is right.
5. `made` is less than 30 days old and at most 10 minutes ahead.
6. `phone` is not on its list of removed keys.

The phones that could already get in are told.

A phone takes a computer on a grant only if `phone` is its own key, `signer` is a phone it compared digits with, `computer` is not on its own list of removed keys, and 4 and 5 hold.

A phone signs grants only for phones it compared digits with, for the computers it is in that are on the account. It signs them again every week while that stays true, so a grant dies a month after its signer stops meaning it. Our server holds grants until the phone they are for asks. It can't make one.

### Removing

```
text    = "kalareach-remove-1\n" account "\n" removed "\n" made
removal = {"account","removed","made","signer","sig","grant"}
```

A computer applies a removal when `sig` is right and `signer` is a phone that may get in, whether the removal comes from our server or from a phone. One that names the computer's own key signs the computer out, and only if `account` is the one it is signed in to. A signer that isn't yet can send along the `grant` that lets it in, signed by a phone that may. The grant's age doesn't matter here, because a removal only takes away. The computer ignores a removal that it has applied before, or that is older than its pairing with that key (with 10 minutes for clocks that differ).

It then forgets the key, closes its connections and writes the key on its list of removed keys. Every removal fills that list, also `kr remove` and a phone that removes a computer. A key on it never gets in on a grant. Only a code, or digits compared at that computer, takes it off.

A phone sends the removals it knows to each computer until that computer has confirmed them, and shows the ones that still wait. A computer hands the removals it applied to each phone that connects. A phone obeys a removal signed by one of its own phones: it forgets the key and signs nothing more for it.

## What our server keeps

Your email address. For each computer and phone: its name, its public key, whether it is a computer or a phone, and when it was added. Grants and removals. A hash of each sign-in token, and a hash of a sign-in code for at most ten minutes.

Removing a device deletes its row, its token and its grants. Signing out does the same for that device. Deleting the account deletes every row of it.
