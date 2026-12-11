# KalaReach terminal reference

This describes the terminal engine in `crates/kr-term`: the `kr-vt/1` profile, the sequence class
table, the byte policy, the canonical grid, the query broker, snapshots and the physical-terminal
probe contract.

One idea runs through all of it. A KalaReach session is one terminal with several windows onto it,
and some of those windows are somewhere else entirely. The moment that is true, the ordinary
assumption that the terminal in front of you *is* the terminal stops holding, and a lot of terminal
behaviour that has been fine for forty years stops being fine. A query answered by whichever
terminal happens to be attached gives two different answers to two different attachments. A
clipboard write broadcast to every window puts a password on a laptop nobody is sitting at.

So the engine keeps three things singular: one parse of the output stream, one responder for
queries, and one destination for side effects.

## The pieces

| Module | What it does |
| --- | --- |
| `lexer` | The one lexical pass. Frames sequences, validates UTF-8, bounds control strings, decodes tmux passthrough, keeps original bytes and spans |
| `classify` | The section 8 class table, row by row |
| `policy` | One decision per event, and the bounds on side effects |
| `adapter` | Turns an approved event into the actions the grid library applies |
| `grid` | The canonical screen state, on the pinned terminal library |
| `broker` | The only thing that answers a terminal query |
| `lane` | The trusted, bounded path a reply travels back on |
| `snapshot` | Presentation state, deltas, and side-effect-free restoration |
| `probe` | The bounded handshake with a physical terminal |
| `terminfo` | The private pinned `xterm-256color` database and the XTGETTCAP responder |
| `unicode` | The pinned width model, whose functions live in `kr-width` so that a phone measures with the same tables |

The input encoder is not a module of `kr-term`. It is the crate `kr-keys`, which depends on `kr-protocol` alone, so that every client, a phone included, spells a key, a paste and a pointer event the same way. `kr-term` uses it to spell the console's key records as legacy input (`win32::legacy_within`), so a Windows console and a Unix terminal spell a key the same way. `crates/kr-keys/tests/encoder_vectors.rs` holds it to the hand-written vectors in `fixtures/terminal/client-encodings.json`.

## The class table

Every sequence gets exactly one class. There is no sixth class for "probably harmless".

| Class | Meaning |
| --- | --- |
| `D` | Display. Applied to the canonical grid, and forwarded unchanged in direct mode, except to the recipient of a share, who is not sent the commands that set a title, open a link, report a working directory or mark a shell's prompt |
| `M` | Mode. Tracked and forwarded live; a title is not forwarded to the recipient of a share |
| `Q` | Query. Consumed here; the broker answers |
| `S` | Side effect. Consumed here and routed to one named destination under policy |
| `X` | Extension. Consumed, with a rate-limited diagnostic |

`X` is the default, and it is the default twice over. An unrecognised CSI final or an unknown OSC
selector is `X`. So is a *recognised* sequence in a form the profile has not qualified: an
unsupported parameter, subcommand, resource or flag falls through to `X` rather than travelling on
inside a sequence that looks familiar. Recognising the final byte is not the same as supporting
what the sequence says.

`classify.rs` implements the table in the order the rows appear in the specification, and
`fixtures/terminal/classes.json` holds one case per row with the classes, the spans and the exact
bytes.

Some rows are spelled out here.

**Named C0 exceptions.** NUL and DEL are `D`. Both are stream padding that every terminal discards,
they appear constantly, and classifying them as `X` would produce a diagnostic per occurrence
without telling anyone anything. Every other C0 control the table does not name is `X`.

**ENQ is a query with no answer.** kr-vt/1 has no answerback string, so the broker consumes the
request and replies with nothing. That is the sequence's own defined behaviour for a terminal
without one, and it is better than letting the request travel on to a terminal that does.

**A colon sublist belongs to SGR.** `CSI ? 3 : 7 h` is not a request to set mode 7. The leading
value of a slot is the one the table names, and a sublist anywhere but SGR makes the whole sequence
an extension. So does a sequence the parser could not keep whole: the part it dropped could have
carried a mode the profile refuses.

**SD shares a final byte.** `CSI Ps T` is scroll-down. `CSI Ps ; Ps ; Ps ; Ps ; Ps T` is xterm's
highlight mouse tracking, which the profile does not advertise. One parameter is the scroll; more
than one is the tracking request, which is `X`.

**The window-manipulation row splits three ways.** Geometry and window-state reports (`11`, `13`,
`14`, `15`, `16`, `18`, `19`) are `Q`. The title stack (`22`, `23`) is `M`, and its second parameter
names which title: `0` for both, `1` for the icon name, `2` for the window title, and nothing else.
Everything else asks for a physical window change and is `X`, because rows and columns belong to the
size owner.

A selective push saves only the title it names, so a saved title and an absent one are different
things: popping a title nothing saved leaves the current one alone rather than clearing it.

**A parameter that selects an operation is never reduced.** Counts and coordinates are bounded by
what the grid can act on, because a cursor movement cannot do more than fill the screen. An erase or
tab-clear parameter is not a count: at every value it is a different operation, so reducing it would
silently do something else. Those values are checked against their own set instead, and a value
outside it is `X`.

The repeat request (`CSI b`) draws the last printed character again through the path text takes, so it honours a pending wrap. The library's own repeat does not, and is not used.

**Keyboard negotiation is checked before it travels.** Only `modifyOtherKeys` resource 4 at level 0,
1 or 2 is qualified, and only the Kitty keyboard flags in the profile's subset. `CSI > 16 u` asks
for text association, which the input encoders cannot produce, so it is `X` rather than a flag the
application believes it got. A colon sublist belongs to ordinary SGR and nowhere else, so
`CSI > 4 : 99 m` is not a level.

The flags in force are a mode, and a mode is forwarded live: `CSI = flags ; mode u` goes to a
direct terminal unchanged, because a terminal that did not see the negotiation would keep sending
the old encoding, which is exactly the mismatch the negotiation exists to prevent. The profile
still tracks it, and still keeps it away from the canonical grid, which has nothing to do with key
encodings.

**The Kitty keyboard stack is virtualised, like the title stack.** `CSI > flags u` and
`CSI < count u` stop at the engine. The stack a direct attachment's terminal holds belongs to
whatever was running when the attachment arrived: an application inside the session that emits
`CSI < 65535 u` would empty it, and a program that had pushed an entry before would then pop into a
state that is not its own. So the session keeps a stack of its own, sixteen entries deep, one for
each screen buffer, and a push or a pop leaves the attachment projecting. The restoration that
projection produces installs the resulting flags as an absolute state, so a direct attachment
receives only flag settings and never a push or a pop, and the flags it needs still arrive. A push
or a pop the profile does not qualify is `X`: it changed nothing, so it needs no projection either.

Each screen buffer keeps its own flags and its own stack, so a full-screen application's
negotiation cannot leak into the shell's when it exits, and both travel in a snapshot. A
restoration puts back no more than a session could have built: every entry is masked to the
qualified flags and the stack is cut to its depth, into an array of exactly the entries kept.

**DECSCA is not classified as display.** Nothing in the profile implements selective erase, so the
attribute is `X` and DA1 does not claim `6`. Advertising a capability and then dropping it is worse
than not advertising it.

**Only qualified colour selectors are colours.** The Tektronix colours (OSC 15, 16, 18 and their
resets) have no canonical state here, so asking about one or setting one is `X`.

## Controls inside a sequence

A terminal performs a C0 control where it appears, even in the middle of a control sequence, and
carries on collecting the sequence around it. So does this engine: the controls are kept with the
sequence they were found in, performed in order before it, and each one is decided on its own, so a
bell inside a cursor movement still reaches the lease holder and a line feed still moves the screen.
The sequence itself then happens as though the controls had not been there.

The bytes stop there. Forwarding them would perform each control a second time, once by this engine
and once by the terminal reading the same bytes, and a repainted screen is a smaller price than two
bells. NUL and DEL are the exception both ways: every terminal discards them, so they are discarded
here and the sequence still travels.

## The byte policy

kr-vt/1 is a UTF-8 profile, and the lexer validates that properly: shortest form, no surrogates,
nothing above U+10FFFF. Malformed input becomes U+FFFD with a named cause, and the causes are
pinned in `fixtures/terminal/byte-policy.json` rather than left to whatever the decoder happened to
do.

Five rules are easy to get wrong, and each one has a fixture.

**A scalar's continuation bytes are never C1.** `Ü` is `0xC3 0x9C`, and `0x9C` is the eight-bit
string terminator. Inside a scalar it is a continuation byte and nothing else. On ground, where no
scalar can begin with it, a byte in `0x80..=0x9F` is recognised as its C1 control and classified
exactly like the seven-bit form: `0x9B` opens a control sequence, `0x9D` an operating system
command, and so on.

**Inside a control string, only the seven-bit terminator ends it.** The same `0x9C` that is a
terminator on ground is ambiguous inside a title, so kr-vt/1 requires `ESC \` (or BEL, for an
operating system command) there. A title containing `Über` survives intact.

**A well-formed scalar in the C1 range is text, and kr-vt/1 replaces it.** `0xC2 0x9B` decodes to
U+009B, the CSI control. It arrived inside a scalar, so it is never executed; it becomes U+FFFD and
what follows is ordinary text.

**Escape doubling belongs to tmux.** `ESC ESC` is one escape of payload only inside a recognised
tmux passthrough envelope, which doubles escapes for exactly that reason. Anywhere else an `ESC`
that is not followed by `\` abandons the string and starts a new sequence, which is what a physical
terminal does. A general doubling rule would let a title hide a clipboard write: the engine would
frame the whole thing as one title and forward its bytes, and the terminal on the other side would
end the title at the escape and run the clipboard write.

**Nothing that is not plain text reaches a physical terminal.** That covers a raw eight-bit
introducer, and it covers a control-string payload carrying invalid UTF-8 or a control scalar. Such
a sequence is still classified normally and still reaches the canonical grid, with its payload
sanitised into U+FFFD and printable text on the way; its original bytes are never forwarded, because
a terminal would frame them somewhere other than where this engine framed them.
`DirectDisposition` carries the decision on every event:

- `Forward`: the original bytes go to the attachment unchanged.
- `RequireProjection`: the bytes cannot go to a physical terminal, so the attachment projects.
- `Withhold`: the bytes stop here, because the engine answered, routed or consumed them.

The engine withholds in two more cases the class table cannot see: a sequence the canonical grid
does not implement, and a hyperlink that would pass the session's bound. Both are consumed with a
diagnostic, so `FeedOutcome::forward` is what a direct attachment actually sends.

### Bounds

A control string is bounded at 64 KiB, except OSC 52 which has its own 1 MiB bound. Past the bound
the lexer stops collecting and starts discarding in constant memory, and while discarding, `ESC` no
longer ends the string and starts a fresh sequence. The string ends at a real terminator, at CAN or
SUB, or at the end of the stream. It never ends on an elapsed byte count, because a byte count does
not establish a sequence boundary: inventing one is exactly how the suffix of an oversized payload
gets executed.

A sequence prelude is bounded too. Past 256 retained bytes the parser keeps its framing state and
the span length and stops retaining bytes, so `CSI` followed by two megabytes of digits costs
nothing, and the sequence becomes an extension.

A NUL or DEL byte inside a prelude is consumed and ignored rather than abandoning the sequence, so
`CSI 5 NUL ; 3 H` still moves the cursor to row 5, column 3.

### tmux passthrough

`DCS t` with a payload beginning `mux;` is a passthrough envelope. The lexer undoubles the escapes
and re-lexes the payload with the same parser and the same policy, one level deeper, to a maximum
of four. Beyond four the envelope is discarded with a diagnostic.

Nothing changes inside an envelope. A query at depth three is still answered by the broker and still
never forwarded. What does change is the disposition: an envelope is consumed, so its decoded
display and mode events require projection rather than forwarding.

### Cells, reads and combining marks

kr-vt/1 uses a pinned legacy codepoint-width model: every scalar that has a width of its own takes
that many cells, ambiguous characters are one cell, and a zero-width scalar takes none and belongs
to the cell before it. A multi-scalar emoji sequence therefore takes one cell per scalar that has a
width: U+1F469 U+200D U+1F4BB is four cells, not two, and a thumbs-up with a skin-tone modifier is
four, not two. The profile does not advertise mode 2027 and does not pretend to implement it.

That model is a release-profile pin, not something read off a terminal's name. A destination
declares a terminfo entry, and two terminals declaring `xterm-256color` can still measure an
ambiguous-width character differently, so an identity counts as width-qualified only once that
terminal has been measured against the pinned table. Nothing is refused over the difference: a
projection addresses every cluster absolutely, so a character a destination draws wider costs that
character's own cell and nothing after it, and the attachment names the destination as unqualified
in what it reports rather than leaving the person to assume otherwise.

The grid library's own cluster reducer is more modern than that: it folds emoji sequences, Hangul
jamo and more into single cells. The qualified change is in what the library is given rather than in
the library: a run that is not plain ASCII is cut at every cell, so the reducer never sees two of
them in one call and the cell count follows the pinned model. Listing the joins to cut at would be
faster and wrong, because the list is longer than emoji and grows with the library; cutting at every
cell costs nothing on ordinary output, because plain ASCII is not cut at all.

The library also keeps a row in one of two representations, and the compact one stores the row as a
single string. Reading that string back by clustering it again would undo the cut, so the pinned
revision has a compact row record where its cells are whenever clustering would not give them back.
A row therefore keeps the cells it was given, on screen and in the scrollback alike.

The width functions are in a separate crate, `kr-width`, over the pinned library's cell crate. This
is because it contains the width function and the tables it uses. It is used by `kr-term` for its
grid and re-exported from there, and it is used directly by a client that paints the screen it was
sent. The crates in the library that hold terminal state depend on a terminal-mode crate that does
not have a target for Apple's mobile systems, but the cell crate does. This allows measuring text on
a phone with the same tables the terminal engine uses, so it will put a run of mixed-width
characters in the same columns on a phone as on a desktop. A test holds `kr-width` to
`wezterm_term::grapheme_column_width`: for each scalar, for each row of
`fixtures/terminal/width.json` and for a generated corpus of sequences, the two functions must come
out the same. A run's width is the sum of its scalars' widths, because the function itself caps a
cluster at two.

Below U+0300 `is_zero_width` does not look scalars up in the table, because almost nothing there is
zero width. The exceptions are the C0 and C1 controls, which never reach it, and U+00AD, which the
table gives no cells and which `is_zero_width` reports as having one.

Three rules keep the answer the same however the reads fall.

1. A text run holds back its final cell until the next read, so `e` and a combining acute that
   arrive in different reads still land in one cell.
2. `Engine::quiesce` releases that cell, and the session loop calls it when a read returns nothing.
   A snapshot calls it itself and hands back the output the settling produced, so a settled screen
   is what the snapshot describes and a direct attachment still receives those bytes.
3. A combining mark that arrives *after* the cell has been drawn joins it anyway: the grid writes
   the cell again where it already is, with the mark on it. Nothing moves the cursor, nothing is
   printed and insert mode plays no part, so the marks cannot shift the cells beside it or wrap the
   row, and the width cannot change because a zero-width scalar adds none. Without this, quiescing
   between two scalars would lose the mark. The marks of a cell that arrived together go the same
   way, so that both orders produce the same cell.

The cell a mark joins has to still be the cell that was drawn: a resize reflows the rows and
eviction moves them, so the write checks what is there first and drops the mark rather than
overwriting whatever moved in. The write takes a sequence number of its own, so the row counts as
changed and the mark reaches a client reading deltas.

The result is checked by feeding every case one byte at a time, settling the screen after each byte,
and requiring the same screen as the single-read answer.

A cell is bounded at 64 bytes, which is the per-cell content bound: past it the marks are dropped
and reported as a truncation, so a run of combining marks cannot become one unbounded cell. The
bound also stops the redraw above from growing a cell without limit across quiet periods.

## The canonical grid

The grid is built on a pinned revision of `wezterm-term`. The library is used for the cell model,
wrapping, scroll regions and the alternate buffer, and it is used through a narrow door.

### Why there is no second parse

The specification forbids trusting two independent parses to agree. This crate removes the second
parse rather than reconciling it. The engine frames and classifies a sequence once, and
`adapter.rs` hands the library an already-decoded action through `Terminal::perform_actions`. The
library never sees a byte of the output stream, so it cannot frame anything differently, and it
never sees a sequence the policy layer withheld.

What remains is the mapping, and it is qualified by measurement rather than by argument. The library
marks a sequence it does not understand as unspecified, at any nesting, and the adapter looks for
that inside mode and colour containers as well as at the top level. When the class table approves
something and the library shrugs, the engine consumes it: the grid does not apply it and the bytes
are not forwarded. Half-understanding a sequence is worse than refusing it, because the canonical
screen and the physical terminal would then disagree about what happened. Every fixture asserts the
count of such sequences is zero for the supported corpus.

Three kinds of sequence never reach the library, because the profile owns them outright:

- the virtualised title stack (`CSI 22 t` and `CSI 23 t`) and the virtualised Kitty keyboard stack
  (`CSI > flags u` and `CSI < count u`),
- OSC 633, which the library does not model, and
- DEC modes 66, 67, 1007 and 1034, which change what a keyboard or mouse encoder produces and
  nothing about the screen.

### The library qualification record

Repository: `https://github.com/kalapowered/wezterm`
Revision: `f3227b5b167844e03ca588ad7093b3975602d287`

That revision is `https://github.com/wezterm/wezterm` at
`699fd77b44641c43476c945054cfae6518dbd632` plus the seven changes listed below, each of which is
a published change to the smallest surface that gives it.

The revision serves kr-vt/1 for these reasons.

1. It accepts already-parsed actions, which is what makes the second parse unnecessary rather than
   merely discouraged.
2. The width model is configuration, not a fork. `UnicodeVersion { version: 9, ambiguous_are_wide:
   false }` is exactly the pinned kr-vt/1 model: the last table generation before the Unicode 14
   emoji presentation selectors changed the width of existing sequences, with ambiguous characters
   one cell and combining characters none.
3. In-band resize and DECCOLM never reach it, because the policy layer classifies them before the
   reducer sees anything. Whatever the library supports there is not part of the profile.
   Clustering is different: ordinary text does reach its cluster reducer, so the text is cut before
   the joins that would disagree with the pinned width model. See "Cells, reads and combining
   marks".
4. It is constructed with a writer that accepts bytes and delivers none, and counts them. Every
   reply comes from the broker, and every fixture fails if that count is not zero.
5. It clusters the text of one call to its action interface, which is why the engine holds a text
   run's final cell until it knows what follows, and why a mark arriving later is applied by
   drawing that cell again.

The Unicode data behind the width model is pinned by the same revision: `emoji-data.txt` dated
2020-01-28 and `emoji-variation-sequences-14.0.0.txt` dated 2021-06-08.

#### What the revision adds

The first four rows are the four pieces of state that section 8 lists and the upstream revision
keeps without letting a consumer read them. Each is a published accessor over the smallest surface
that provides it, and each is what a snapshot needs rather than a convenience. The last three rows
serve the engine's rule for privacy mode: it keeps no row above the live screen while the mode is
on, and no row of that interval afterwards.

| Accessor | Why the profile needs it |
| --- | --- |
| `TerminalState::pending_wrap()` | Section 8 lists pending wrap among the restored state. The same cursor coordinates place the next character in different cells with and without it, and at the bottom-right corner that character decides what scrolls |
| `TerminalState::saved_cursor()`, a shared reference to either buffer's saved cursor, with the saved rendition and character sets among its public fields | Section 8 lists saved cursors among the restored state, and a saved cursor that carries only a position restores the wrong colours from the wrong origin. Each buffer keeps its own, so a restoration reads both |
| `TerminalState::inactive_screen()` | Section 8 requires a restoration sequence to reproduce **both** buffer states, and the accessor upstream exposes returns whichever buffer is active. Copying the primary buffer aside on every switch would be a second copy of state that can drift from the first, which is the failure the single-reducer rule exists to prevent |
| `Line::compress_for_scrollback()` keeping the cells, attributes and wrap markers it was given | The pinned width model gives a cell to every scalar that has a width of its own, and a compact row that worked out where its cells are by clustering its text again would join adjacent scalars and drop the columns they held, so the compact form keeps the cell boundaries it was given |
| `Line::caller_mark()` and `Line::set_caller_mark()`, a mark that goes with a line's content through a clone, a split, a rewrap and a join | A row's position is not its identity. A reverse index, an insert or a scroll moves a row past any position the engine could record, so the engine marks the line itself. The mark goes with the line through the operations the engine uses: a clone, a split, a rewrap, a join, and the moves of whole lines by a reverse index, an insert, a delete or a scroll. Two paths of the library copy content without the mark, and the engine reaches neither: the library's own repeat of the last character, which the engine takes out of the stream and draws itself, and the helper that makes a new line from columns, which the engine does not call |
| The scrolls inside left and right margins, carrying a line's caller mark to the line that receives its cells | Those scrolls copy cells between two line objects instead of moving the lines, so a mark that only travels with the line object would stay behind while the cells it describes moved |
| `TerminalState::primary_screen_mut()`, the primary buffer with its scrollback, whichever buffer is active | While a full screen application holds the alternate buffer the library lends out only that buffer for writing, so the rows the primary buffer holds above its screen could not be given up until the application left |

`kr_term::unicode::LIBRARY` carries the same record in the crate, and its `required_patch` list is
empty: the pinned revision exposes everything section 8 asks a snapshot to carry.

#### What constrains the direct compatibility profile

These are the behaviours the profile records as constraints on direct mode. The first two are not
bugs in the canonical state, but mean that a physical terminal needs to be qualified against them in
order for direct mode to be offered. The third is a difference in where the pinned library leaves
the cursor; both terminals tested report a different column from the library's. The fourth is where
a soft reset leaves the buffer, the fifth is what it leaves saved, and the sixth is what a restored
cursor does with a pending wrap:

- **Cells follow the pinned width model, not the terminal's own clustering.** U+1F469 U+200D
  U+1F4BB takes four cells here. A physical terminal that applies its own grapheme clustering draws
  two, and every later column on that row disagrees, so it is not qualified for direct mode whatever
  it reports. `fixtures/terminal/width.json` pins both margins of this case, along with emoji
  modifiers, regional-indicator pairs and keycap sequences.
- **A wide cell may overhang the right margin.** Writing a two-cell character in the last column of
  a five-column grid leaves a six-cell row and sets the pending wrap, where xterm blanks the last
  column and wraps the character. The fixture records the canonical result, and a projected renderer
  clips or safely replaces the overhanging cell.
- **The cursor stops one column short after a wide character that ends on the last column.** In the
  pinned library, when a wide character that ends in the last column of the line is printed, the
  cursor is left in the first column of that wide character. In xterm, and in the two terminals that
  have been measured for this purpose, the cursor is left at the last column of the line (the grid
  reports the column the library leaves the cursor at). The differences with each terminal are
  described under `wide.wide-character-two-cells-from-the-edge` in the section on physical
  terminals.
- **A soft reset keeps a terminal on its current buffer.** The library returns to the primary
  buffer, so an application that goes on drawing after a soft reset from the alternate buffer draws
  on the primary buffer, where xterm would draw on the alternate one. A direct terminal is not left
  on the other buffer: it is redrawn from the canonical screen, as described below, and that puts
  it on the primary buffer.
- **A soft reset clears the saved cursor of both buffers.** xterm saves a fresh cursor in the buffer
  that is showing, at home and with whatever wrap was pending, and keeps the other buffer's. The
  product follows the library. In xterm and here alike, a restore in the buffer the reset leaves
  showing goes home with the ASCII sets and the shift in. xterm and the product differ in a few
  places. A wrap that was pending at the reset stays pending in xterm's fresh cursor, so the next
  character goes to the second row; here it goes to the first. The faint, crossed-out and doubly
  underlined states stay set in xterm, whose reset leaves them and whose save keeps them; the
  library clears the whole pen. A cursor a program saved in the other buffer before the reset, and
  has not saved again since, comes back there in xterm; here a restore goes home. Entering the
  alternate buffer through mode 1049 is such a save. A program that leaves the alternate buffer
  after a soft reset gets that cursor back in xterm; here the library does nothing on that leave,
  so the cursor stays where the reset left it. Putting these right would need the engine to put a
  saved cursor back, rendition and character sets included, and nothing but a sequence that moves
  the screen can.
- **`ESC 8` gives a pending wrap back.** The library saves the wrap with the cursor and restores it,
  as xterm does, so after `ESC 7`, a move and `ESC 8` the next character goes to the row below.
  Terminal.app and iTerm2 restore the position and not the wrap, and the next character lands on the
  last column (`autowrap.pending-survives-save-and-restore`). A terminal that does not give the wrap
  back places that character in a different cell from the grid. A restoration does not reproduce a
  saved wrap, because only a print into the last column sets one and the restoration does not print
  that cell again, so it counts the wrap as something it did not carry.

A soft reset needs no rule of its own for a direct terminal. Every soft reset advances the
projection, so each direct attachment is told to begin again and is drawn from the canonical screen,
and the reset itself never reaches its terminal. Whichever buffer the reset came from, the terminal
then shows the buffer the canonical screen shows. The restoration sends no soft reset either,
because terminals disagree about what one does (see "The terminals the host hands the stream"). It
writes the plain state its screen is drawn under and saves the cursor with `ESC 7`, once where the
terminal stands, once in the alternate buffer and once in the primary buffer, with the cursor hidden
from its first byte. A switch of buffer can bring back a link that a terminal saved with its cursor,
so the restoration closes any link the stream left open after every switch. The canonical screen
keeps a pending wrap through the reset, as xterm's does, and a redraw cannot leave a wrap pending,
so an attachment drawn while the wrap is still pending is shown a projection, as it is for a
soft-wrapped row or any other state a redraw cannot carry. It is handed the stream again once the
session's output goes quiet on a screen a redraw can carry, once a change of the session's size
leaves one, or once a window report from a terminal whose window changed, or that the session has
told to begin again, finds one. Otherwise the redraw leaves the attachment on the stream.

A full reset is not among these behaviours, because the engine makes it match xterm. The library
keeps whatever was saved across a full reset. A program that restores a cursor afterwards would land
where it saved the cursor before the reset, while a terminal that follows xterm puts it at home. So
the engine saves a fresh cursor in the buffer the reset leaves showing, from the cursor the reset
has just homed, as xterm does. A restore after a full reset then finds the terminal as it starts.
The buffer that is not showing keeps what it saved, which is also what xterm does.

## The query broker

The worker is the only responder. No query is forwarded to an attached terminal, no attached
terminal is asked what it can do on the application's behalf, and no answer describes anything
except the virtual profile and the session's own state. Every reply is built by the broker, in
seven-bit form, out of the profile's own bytes: nothing from a request is ever copied into a reply.

| Query | Answer |
| --- | --- |
| DA1 (`CSI c`, `ESC Z`) | `CSI ? 62 ; 22 c` |
| DA2 (`CSI > c`) | `CSI > 41 ; 1 ; 0 c` |
| DA3 (`CSI = c`) | `DCS ! \| 4B520001 ST` |
| DSR status (`CSI 5 n`) | `CSI 0 n` |
| CPR (`CSI 6 n`) | `CSI row ; col R` |
| DECXCPR (`CSI ? 6 n`) | `CSI ? row ; col ; 1 R` |
| Printer (`CSI ? 15 n`) | `CSI ? 13 n` |
| User-defined keys (`CSI ? 25 n`) | `CSI ? 20 n` |
| Keyboard (`CSI ? 26 n`) | `CSI ? 27 ; 1 ; 0 ; 0 n` |
| DECRQM | `CSI [?] mode ; status $ y` |
| Text area (`CSI 18 t`) | `CSI 8 ; rows ; cols t` |
| Screen size (`CSI 19 t`) | `CSI 9 ; rows ; cols t` |
| Window state (`CSI 11 t`) | `CSI 1 t` |
| Pixel geometry (`CSI 13/14/15/16 t`) | Zero |
| XTVERSION (`CSI > q`) | `DCS > \| KalaReach(kr-vt/1) ST` |
| DECRQSS | `DCS 1 $ r <setting> ST`, or `DCS 0 $ r ST` |
| XTGETTCAP | `DCS 1 + r name=value ST`, or `DCS 0 + r name ST` |
| Colour queries | `OSC n ; rgb:RRRR/GGGG/BBBB` with the terminator the request used |
| modifyOtherKeys (`CSI ? Pp m`) | `CSI > 4 ; level m` |
| Kitty keyboard (`CSI ? u`) | `CSI ? flags u` |

DA2 reports a device class, not an identity. Applications read it to decide which sequences to send,
so a VT420-class answer is the useful one; the identity lives in XTVERSION, which names KalaReach
outright. `no_reply_carries_a_physical_terminal_identity` in `tests/broker.rs` asserts that no reply
contains a terminal's name.

A cursor report follows origin mode. With DECOM set the application is working in a coordinate space
that starts at the margins, so a report in absolute screen coordinates would send it to the wrong
place.

The mode reports are where accuracy is most needed. Mode 2027 and mode 2048 report status `0`, not
recognised, so an application can fall back instead of assuming. DECCOLM reports status `4`,
permanently reset, because the geometry owner decides the column count and nothing the application
sends will change it.

Pixel geometry is reported as zero. Raster graphics are disabled, so nothing needs a pixel size, and
inventing one would be worse than reporting none.

The palette is the session's. Colour requests never reach the grid library, so there is one palette
and one thing that answers questions about it.

A colour request may mix mutations with questions: `OSC 4 ; 1 ; #ff0000 ; 2 ; ?` sets one colour and
asks about another. The operations are executed once, in the order they were written, and each
question is answered from the palette as it stands at that point in the request, so
`OSC 4 ; 1 ; ? ; 1 ; #ff0000 ; 1 ; ?` gives two different answers. A request that both asks and
changes stops here and asks the attachment to project, because the change went into the canonical
palette and a physical terminal never saw it. A dynamic-colour request addresses consecutive
selectors, so `OSC 10 ; fg ; bg` sets both.

Every field of a request has to be a colour this palette understands or a question. A field that is
neither is not a smaller request: the canonical palette would not change while a physical terminal's
might, and the two would disagree about the colour of everything drawn afterwards. So the whole
request is an extension.

XTGETTCAP repeats the name it was asked about, so a name is validated before it is repeated: hex
only, bounded length, and printable. Anything else gets the bare failure reply. An application must
not be able to choose the bytes that travel on the trusted lane.

A reply's subject is what decides whether a newer answer may replace a waiting one while the lane is
shedding load, and for a capability or setting report the subject is the name itself rather than a
hash of it. A hash collision there is not a slow lookup: it lets one capability's answer stand in
for another's, and the application reads a reply to a question it never asked.

### The response lane

A reply is not input. It needs no human lease, it never acquires one, and it never looks like a
device, a paste or a root command. Replies are built inside the crate by the broker; anything outside
it can read a reply and write it, and cannot invent one.

Four bounds apply at once, because a query flood is an ordinary thing for a misbehaving program to
do:

- one reply is at most 8 KiB,
- the queue is at most 128 KiB,
- the budget is 256 replies per second, which is also the burst size, and
- a reply that has waited two seconds is dropped rather than written into a conversation that has
  moved on.

When a bound binds, the lane records explicit degraded status and sheds load in a stated order:
refuse over budget first, then collapse an earlier pending reply *about the same subject* when the
queue is full, and drop only when neither is possible. The subject is part of the reply's kind, so a
report about mode 25 can never stand in for a report about mode 7. A cursor report is never
collapsed, because two cursor reports are a sequence rather than two copies of the same fact.

The lane holds replies; the session loop delivers them. `LaneGate` carries what the loop knows about
the write it is about to make, and nothing is taken while a bracketed paste is open on a backend
that cannot interleave, or while a recognised human input frame is part way through being delivered.
The caller also passes its own byte budget, so draining the lane can never crowd out the human input
the same loop is delivering; a reply that does not fit stays where it is, including the first one.

The serial write loop itself belongs to the worker, which owns the pseudo-terminal: ordering a reply
after its query event, closing paste framing on source loss, invalidating an editor fence, and
accounting for every delivered byte are its work. This crate supplies the bounds, the ordering
information (`Response::query_at`) and the gate it needs to do that. Those obligations must be
proved where the pseudo-terminal is, against the worker's own write path: serial delivery, a write
that only partly completes, paste framing closed when the source is lost, replies that stay behind
their queries, and a fence that an intervening write invalidates. A test here could only exercise a
stand-in for the write, which would prove nothing about the write.

Nothing on the lane is history. `reset` drops everything pending, and a reconnecting client is never
sent a reply or a probe answer from before it arrived.

#### The cursor report a root editor waits for

One editor asks the terminal where the cursor is and reads the answer from the same input as every
other byte: PowerShell's, outside Windows. The runtime joins every digit it reads up to the `R` into
the column, so an answer that comes ahead of the report changes the number, and the editor then
stops answering. So while that editor is owed its report, `LaneGate::cursor_report_first` is set, and
`drain` lets the cursor reports out first, in their order, and nothing else until one has gone. The
replies it keeps follow the report in the order of their queries, in the same drain. The writer's
queue gets the same order where it can: a cursor report is placed ahead of the run of replies that
ends that queue, which waits there only behind a fence frame the bridge's writer has not written,
and never ahead of a person's keys or a fence frame.

The editor is owed its report from the moment the worker applies the registration of a read of a
PowerShell root off Windows until a cursor report is queued for the terminal, the editor reports
itself idle (it is reading keys, and an answer now reaches it as keys), it leaves, the integration
is lost, or the session closes. The worker does not tell which program asked: the first cursor
report after the registration is the editor's. Fish asks too, in one write with a colour question and
a device-attributes question whose three answers it reads in the order of the questions, and a
program the person's line started is not the editor; for them the lane keeps the order of the
queries. A program that asks `OSC 11` and then the cursor position, and reads to the report,
depends on that order.

A reply the hold keeps does not age while it is kept: when a cursor report ends the hold, each of them
has the time it had left when it was first kept, so the hold never turns into the lane's two-second
drop. When the hold ends any other way the session tells the lane, no time is given back, and an
answer that is by then older than two seconds is dropped, as it is behind a paste: it would reach
whatever reads next, which did not ask. A reply that had already waited past its deadline when the
hold first kept it is dropped then.

What the rule does not reach is out of the lane's hands: a reply that has left the lane for the
writer, which takes a batch as soon as it is queued unless a fence frame holds it, and a reply that
is already in the terminal's input when the editor asks. The PowerShell module narrows both itself.
Outside Windows its read-line entry waits for the worker's answer to the entry before the editor
starts, so the hold is in place before the editor asks and a question that the worker parsed first
cannot be answered ahead of it (if the answer does not come within the module's budget the read
starts without it), and it reports the reader idle only after the editor has asked, so the hold does
not end early. In the Emacs edit mode it then reads the host's answers that are in the terminal's
input and drops them; in the Vi and Windows edit modes it leaves the input alone. The
shell-integration document says how. An answer that reaches the terminal during or after that read,
and a reply the writer cannot write because the terminal's input is full, are still out of reach. In
a read where the module queues no key of its own, the first idle report comes from the first key
that reaches one of its boundaries, so an editor that never asks where the cursor is (a terminal
with no capability for it) leaves the hold in force until then, or until it leaves. Two limits come
with the rule: a cursor report that is not queued for the terminal (the lane is full or its budget
is spent, the report lapsed behind a shut gate, or the writer's bounds refuse it) leaves the hold in
force until the editor is reading keys, leaves, the integration is lost or the session closes, and
the lane's bound of 128 KiB applies to what it keeps. A report that was queued and then lapsed in
the writer ends the hold all the same. The shell-integration document says how the module is
arranged around each.

#### Where a reply is attributed to nothing

A reply has its own kind of batch in the worker's queue for the terminal. It carries no lease epoch,
no paste transition and no authority deadline, holds no lease and is counted apart from the person's
bytes, so nothing that is about a person or a grant is decided by it. The worker's queue gives the
replies a share of 64 KiB inside the session's 1 MiB budget. The share is what the replies hold: the
bytes queued for the terminal that are neither written nor dropped. It is not the queue less the
current lease's count. A takeover ends the lease's count and leaves the previous holder's stale
keystrokes in the queue until the writer reaches them, and charging those to the replies refused
answers the application had asked for.

Each place the worker attributes input says what a reply does there:

| Place | A reply | Shown by |
| --- | --- | --- |
| Lease holder and epoch | Seizes nothing and takes no lease | `input_lease.rs`, KR-REQ-08.65 |
| An open paste | Waits for it and takes no lease | `terminal.rs`, `reply_lane.rs` |
| The replies' share of the queue | Is charged what the replies hold and nothing a takeover left | `input_domain.rs`, `the_keystrokes_a_takeover_left_behind_do_not_spend_the_answers_share` |
| The lease's byte count and the count a takeover discards | Is in neither, and is not discarded | `reply_lane.rs`, `a_takeover_counts_the_holders_keystrokes_and_leaves_the_hosts_answer_alone` |
| The receipt of `input.write` | Is in neither `forwarded_bytes` nor `held_prefix_bytes`: they count what the recogniser returned for that write | None; no state shows a reply in a receipt |
| The writer's check of a lease epoch and an authority deadline | Has none to be checked against, so it is written | `input_lease.rs`, `a_takeover_stops_the_keystrokes_waiting_for_the_terminal_and_not_the_hosts_answer` and `authority_that_ends_while_a_batch_waits_stops_the_keystrokes_and_not_the_hosts_answer` |
| Input held for a reader transition, and the `editor_busy` event's `released_input_bytes` | Revokes a reserved launch and releases the person's held keys; the count is those keys, under the holder's attachment and epoch | `fence.rs`, `the_client_is_told_the_editor_was_busy_after_the_hosts_answer_released_its_keys` |
| The root editor's launch and fence | Revokes the launch and invalidates the fence | `fence.rs`, KR-REQ-08.49 |
| A PowerShell root editor owed the reply to its cursor question | The cursor report goes first and every other reply waits behind it, never behind a person's held keys, so a key typed meanwhile can reach the terminal before a reply that waits | `reply_lane.rs`, `a_cursor_report_is_written_ahead_of_the_answers_to_the_questions_before_it`, `fence.rs`, KR-REQ-08.48 |
| The origin of an accepted line | A line accepted on a fence the answer took away is unverifiable; one accepted on a fence proved again after the answer is judged on that fence | `fence/driver.rs`, `a_line_accepted_after_an_answer_is_attributed_only_on_a_fence_proved_after_it` |
| The process-activity mark | Is a hint to process supervision, set once for each look, and not a record of a person's activity, so there is nothing to attribute | None |
| The journal | Is not journalled: the host keeps no record of input | `input_lease.rs`, KR-REQ-08.66 |

## Side effects

A side effect leaves the terminal, so it goes to exactly one place: the attachment that currently
holds the input lease. With no lease there is no destination, and the effect becomes a durable host
event that a person can see later. There is no broadcast.

| Sequence | Effect |
| --- | --- |
| BEL | One bell to the lease holder. Never replayed, never broadcast |
| OSC 9 (message) | Notification |
| OSC 9 ; 4 | Progress report |
| OSC 99 | Notification, when its metadata is inside the qualified subset |
| OSC 777 ; notify | Notification |
| OSC 52 write | Clipboard write to the lease holder, under its own local policy |
| OSC 52 read | Empty response by default, sent without consulting any client |

Subcommands are recognised explicitly, and a value that is present and invalid is never confused
with one that was left out. An OSC 9 with an unrecognised numeric subcommand, an OSC 777 that is not
`notify`, an OSC 99 without a payload, an OSC 9 progress report whose state is outside 0 to 4 or is
not a number at all, a progress percentage above 100: all `X`. OSC 99 metadata is checked key by
key, and the qualified keys are the identifier, the payload part, the done and encoding flags, the
urgency and the display condition; anything else, including a notification action, is `X`. Those
keys are acted on rather than merely allowed: `p` says whether the payload is the title or the body
and `e=1` says it is base64. A notification that says more of it is coming (`d=0`) is `X`, because
this profile delivers a notification when it arrives and nothing would assemble the parts.

OSC 52 has two bounds. The encoded string is bounded at 1 MiB in the lexer, so a larger one is
discarded as an oversized control string and never becomes a clipboard operation at all. Inside that
bound, the policy layer applies its own limit and rejects an oversized write *whole*, because a
truncated secret is still a secret.

## Observations

OSC 7, 133, 633 and 1337 carry what an application says about itself: a working directory, a prompt
boundary, a shell-integration property. `FeedOutcome::observations` carries them, bounded and
labelled with their source.

They are observations and nothing more. A working directory an application printed cannot establish
a filesystem grant, and a prompt marker cannot stand in for an authenticated editor event. They are
carried because a projection and a person find them useful.

## Snapshots and reconnection

A snapshot is presentation state. It is not a serialised process and not a durable parser
checkpoint. It carries the projection generation, the active buffer, the canonical dimensions, the
viewport, the cursor, the margins, the current rendition, the tab stops, the character sets, every
tracked mode, the keypad mode, the keyboard protocol an input encoder has to reproduce with each
buffer's virtual Kitty stack, the titles and the virtual title stack, the hyperlink ranges, the
whole palette with its source, and paged rows with stable identifiers and wrap markers.

It also carries the pending wrap, the saved cursor of each buffer with the rendition and character
sets that were saved with it, and the rows of the buffer that is not showing. A saved cursor is
`None` only when that buffer has saved none, so a restoration never invents one: a client told a
saved cursor is at the origin would restore it there. A full reset saves one in the buffer it leaves
showing, and a soft reset leaves none, as the compatibility profile describes.

Wherever the wire carries a hyperlink (on a run, on a range, as the open link, or in a saved
cursor), it is the target together with the parameters the application gave it, spelled as
`key=value` pairs in key order, separated by `:`. Two links to one target are two links to a client
when their parameters differ. That is what keeps a link that wraps onto the next row one link, and
two links to one target two. A client that draws the screen into a terminal opens each link with its
parameters.

The recipient of a share is told the screen as the share's issuer was shown it: the text and how it
is drawn, and none of what sits behind that text. The titles, the virtual title stack and every link
target are left out of a restoration, of a snapshot's header and rows, of an update and of the
bytes that follow: the text of a linked word arrives and its target does not, and no title does.
The bytes that follow are the stream without the operating system commands that only describe the
screen (a title, a link, a working directory, a shell's marks), which the engine names apart from
the commands that change its colours. The pieces that remain keep the positions of the raw stream
they started at, so a gap between two of them shows how many bytes were left out and not what they
said. The daemon says that an attach was decided under a share, and the worker draws that attachment
this screen; a device under its pairing grant, whose pairing no preview described, is drawn the live
screen with its titles and link targets, as the owner's own terminal is drawn the whole screen. Every
worker of a level this release retains states that it narrows an attachment this way, and the
daemon asks every worker to attach a share; a daemon of level 0.74 or earlier did not ask a worker
that did not state it.

The cursor a snapshot names is the committed output cursor, not the read offset: it is the point
every delivered event has reached. Taking a snapshot settles the held cell, and `Engine::snapshot`
returns what that settling produced alongside the snapshot, so a direct attachment that is already
forwarding still receives those bytes instead of silently missing them.

### Restoration cannot do anything twice

A terminal's history is full of things that were events when they happened: a bell, a clipboard
write, a notification, a query. Replaying the bytes would do all of them again, to whoever happens
to be attached now.

So restoration does not replay bytes. `restoration_operations` returns `RestoreOp`, a closed set
with no member that can ring, copy, notify, download, launch or ask anything. Modes and the buffer
choice come before the rows, so a client never paints into the wrong buffer, and the cursor comes
last, so the screen is never left mid-repaint with a live cursor on it. Historical hyperlinks are
restored as inert metadata; activating one needs the user and the client's own policy.

### Entering live forwarding

Forwarding may only start where the parser stands on ground: no incomplete scalar and no incomplete
control sequence. Output does not stop for the handoff, so the attachment waits, and if 250 ms pass
without a boundary it stays in projected mode and tries again later. Waiting longer would not make
the stream safer; it would only delay showing the person their screen. `LiveForwardingHandoff`
implements the rule, and it works from the parser's current state rather than from a retained
checkpoint.

### Deltas and history

A delta names the state it continues from: the cursor **and** the projection generation. Both,
because a projection reset can happen without a byte arriving, so the same cursor can name two
different screens and a client that named only the cursor would be handed a delta against a screen
it never saw. A reset drops the bases taken before it rather than refusing them one at a time, and a
geometry change is one, because every row was laid out for the old width and reflows.

The engine keeps a window of the last 64 bases. A base outside the window, or from another
generation, is refused and the client takes a fresh snapshot instead, which is cheaper than
reasoning about what it might have missed. Inside the window, the delta carries the rows that
actually changed since that point, the modes, title, keyboard negotiation, palette and dimensions
that changed with them, and the presentation state a repaint needs: margins, the current rendition,
the tab stops, the character sets and the hyperlink ranges of the rows it carries.

A history page carries at most 1,000 rows and at most 1 MiB, whichever binds first, and states its
oldest retained row and whether anything below it has been evicted. For a client that is not drawn
the rows above the live screen, the oldest retained row is the live screen's top row and the
eviction mark is always false. The size counts everything the
page carries, including hyperlink targets and per-run bookkeeping, because a page of short heavily
linked rows would otherwise pass the bound several times over. Rows are built a batch at a time
rather than all at once: the rows that do not fit are rows nobody asked to have built, and rows
carrying long hyperlink targets can cost many times the page bound before the first byte is
counted.

### What a projected client receives

A projected attachment is not sent the application's bytes. It is sent the canonical grid as state,
in four kinds of event and always in this order:

| Event | What it carries |
| --- | --- |
| `session.projection.reset` | Discard what is on the screen; a snapshot follows. It names the generation, why, and the revision of the attachment's window the next screen is drawn for |
| `session.projection.snapshot` | Everything a screen is apart from its rows, at one output cursor, with the revision of the window it is drawn for |
| `session.projection.rows` | One page of rows, for a named buffer, with *that buffer's own* oldest retained row and eviction marker. For a client that is not drawn the rows above the live screen, the oldest row is the live screen's top row and the marker is always false. The last page clears `more` |
| `session.projection.delta` | The rows that changed since a named base, and the state that changed with them |

The reset reasons are the facts a client would otherwise have to guess: the attachment has just
joined, the screen buffer changed, the geometry changed, the client's base fell outside the replay
window, retained rows were evicted, or what changed is larger than one bounded update.

A projected client is reset *in band*: the reset and the fresh snapshot arrive on the stream it is
already reading, so it needs no round trip to ask for what it has been given. That is most important
for a geometry change, which can happen while nothing is printing: a client told out of band would
show the old size until it got round to asking. A direct attachment has no such event and is told to
resynchronise.

A page carries at most 1,000 rows and at most 1 MiB, which are the bounds section 8 puts on a
history page. Both buffers are paged, the one that is not showing first, so a client that later
leaves a full-screen application finds what the shell left behind. Retention belongs to a buffer
rather than to a session: the primary keeps a scrollback and gives its oldest rows up at the cache
bound, the alternate keeps none and numbers its rows from its own beginning, and each buffer's pages
carry its own cutoff. A client that has not received a
page with `more` cleared does not hold a whole screen and does not draw one: mixing live output with
an incomplete repaint is the thing the paging exists to prevent.

### Looking above the live page

A client reads its scrollback through the report it already makes about its window. `attachment.
viewport` carries a `position` beside the physical dimensions: `{"row": …}`, a stable identifier
from the pages the client holds, or `{"above": …}`, how many rows above the live screen's first row
the window starts. A null position is the live screen, which is where every attachment starts, and
the field is always present.
The retained rows of a terminal come this way, through the window that shows them, rather than
through a request for rows on their own.

An `above` distance is resolved once, against the live screen as it stands at the moment of the
report, and the answer says which row the window landed on. That is what a client keeps: a distance
would slide away from what the person is reading as soon as the application printed another line,
while a row identifier stays over the same text.

The host then installs the pages that cover the window, through the subscription the client already
holds and charged to its own send queue: the same reset, header and bounded pages a live screen
arrives as. Such a window carries more than a live screen does, so its smallest installation is
measured against the queue that subscription already has, and a window that could not cross it is
refused there rather than accepted and then resynchronised. The rows come
from the retained rows the session still holds, a bounded run at a time, so a window above the live
page is built the same way a window on it is, a bounded run at a time, whatever the session is
holding.

A window that names a row the session has given up is answered with the oldest row there is, and
its pages carry that cutoff and the eviction marker. It is never an error: the rows are gone, and
saying so is the answer. While the window stays above the live page it does not move, because the
rows it holds keep their identifiers however much the application writes; the one thing that moves
it is the session giving up rows below it, and that installs the window again with
`history_evicted` as the reason rather than sending an update naming rows the client has dropped.

Live output goes on arriving the whole time. A client parked in its history is still sent every
bounded update, and what it draws is its own decision. A screen installed for such a window carries
two runs of rows: the window's own, from the rows the session retained, and the live screen's
behind them, so a client that has to be drawn again while it is reading its history is still sent
what the session has written. The window's rows are converted first, against a running total of
what the queue has left, so what a queue that runs out gives up is the part furthest from what the
person is looking at. A screen that is still too large once its pages are built is shortened row by
row, every row to the same share of what is left, and it says so either way.

Two origins travel with every window, because two different things are measured from them. The
rows a client draws are named by the window's own first row; the cursor's row is a line of the
*live* screen. A window above the live page has those two apart, so the viewport carries the live
screen's first row as well and a client places the cursor against that. Without it a cursor would
land on a line of somebody's history.

A window above the live page can still reach into it, and a row that changed and then scrolled out
of the live screen is a row no bounded update can carry: an update names the rows the screen holds
now. Such a window is drawn again rather than advanced. A window entirely above the live page shows
only retained rows, whose identifiers and content a scroll does not touch, so it is advanced like
any other.

A window above the live page is not the live byte stream, whatever this terminal's size is. An
equal-size terminal that was being handed the session's own bytes is therefore served the canonical
grid while it is reading its history, and returns to the byte stream when its window comes back to
the live screen, at a parser-ground boundary like every other transition into forwarding.

An attachment that is shown the live screen and no retained content beyond it cannot place its
window in the history at all. That is section 10's live-screen exception: the rows above the screen
are content the exception never reached, so the report is refused rather than silently answered with
the live screen, which would leave the client drawing as though it had moved. It can still move its
window down or across the live screen, which is its own.

If the attachment has a pairing grant that has the `session.view` permission, includes the live
screen and reaches back to the first moment, it is drawn the rows above the live screen as well,
and can place its window among them. These rows are kept in memory by the terminal engine rendering
the session, and are limited to a maximum of 3500 rows of the primary buffer laid out for the
current width of the session. These rows are not the stored output. A row may exist without any
corresponding stored bytes. No rows are available while privacy mode is on. These rows also share a
row cache of 8 MiB, which gives the oldest rows up first.

### Further down the live screen, and across it

A window shorter than the grid can start below the live screen's first line, and one narrower than
the grid can start at a later column. `attachment.viewport` names the line as `{"line": …}`, and
the column in `column`, which every report carries, so a report of a new size keeps the column the
window had. The host holds each to the last line and column the whole window still fits from and
answers with where the window landed: a line below the first as a line, the first line as no
position at all. It keeps the line rather than a row. The live screen moves whenever the
application writes, and a window on it goes on showing the same lines of it. A buffer switch keeps
the line and the column, because both buffers have the same ones, and so does a canonical resize,
whose screen draws the window from the last line and column it fits from in the new grid.

A row, or a distance above, that lands at or below the live screen's first row is still the live
screen from its first line. So a window leaves the live screen's first line and column only when a
report names a line or a column, and a client that forwards pointer reports as its terminal wrote
them, as the command-line tool does, is never shown a window whose cells are not the canonical
cells. A client that does move its window maps a pointer event at display cell (x, y) to canonical
cell (column + x, line + y) of the live screen before it encodes one, and sends nothing for a cell
off the grid or in the history.

### Which screen answers a report

A report's answer and the screens it causes reach a client from two writers, the connection's and
the subscription's, so either can arrive first. The session's generation and cursor cannot say which
screen answers which report: a window moved on a session that is not writing is drawn again at the
same ones. So the host keeps a revision of each attachment's window. It starts at zero and moves on
by one whenever that window changes: a report of another size, place or column, the owner's own
resize, or a buffer switch or full reset that brings a window above the live page back to the live
screen. The answer to `attachment.viewport` names the revision the report left, and the reset and
the snapshot of every screen name the revision of the window they are drawn for.

The answer also names the presentation in which the report left the attachment (this may be a
viewport if the attachment is not shown the session's own stream). It also names the reason the
attachment is not shown the session's own stream, which is only given when the presentation is a
viewport: the first reason, in the order the summaries list them, that keeps the attachment off the
session's own stream, or null if the attachment is shown the stream. A report that moves an
attachment between the two presentations changes the presentation and the reason together, so a view
shows what its last report produced without asking for the attachment's summary again.

A report that moved the window has its screen queued before its answer is written. One that changed
the size or the presentation is drawn on the client's next subscription, whose first screen names
the report's revision or a later one. One that changed nothing names the revision the client already
holds, and nothing is sent; a refused one changes nothing, the revision included. A screen drawn
again for the same window, for new output, an eviction or a canonical resize, names the same
revision as before. A client waiting on a report therefore takes the first complete screen naming
the answer's revision or a later one, and never takes where its window is from an older screen: a
repaint queued before the report names an earlier revision. The host serves the raw stream only to a
window at the live screen's first line and column, so a client whose next subscription begins with
the stream knows where its window is without a screen.

Moving the window is not input: section 8 puts passive scrollback with focus events and terminal
replies among the things that never seize the input lease, and nothing on this path touches it.

Ordinary output is one delta per batch, and never a repaint. A row larger than a page bound is cut
and marked truncated rather than dropped, so a reader can get past it, and the marker is what makes
the degradation explicit rather than a short row that looks like the application's.

Every message is measured whole before it is sent, rows and state together, against the frame's 1
MiB and the encoding's 65,536 values. A delta carries the state that changed with its rows (a
hyperlink change repeats its target, a title stack can hold twenty of them), so rows that fit a page
say nothing about what the rest of the message adds. One that does not fit is not sent: the client
is given a fresh snapshot instead, which pages.

A whole screen is the one message a client cannot use part of, because a client holding some of the
pages holds no screen. So the installation is measured against that subscriber's own send queue, and
a screen larger than the queue it has to cross is cut to it and marked degraded rather than refused,
resynchronised and refused again.

### The projected renderer

The renderer lives in the client, shared between the command and the companion application, so a
canonical cell goes to the same place wherever it is drawn. Three things together stop a glyph the
destination measures differently from moving anything:

1. **Autowrap is off while anything is drawn.** The renderer clears DEC mode 7 before its first cell
   and puts the session's own value back after its last, so nothing it writes can wrap. Repositioning
   after the damage is not enough: a scroll has already moved every row by then.
2. **Every run is placed absolutely.** A run begins with a cursor address, so a glyph measured
   differently moves nothing after it.
3. **A span the destination cannot reproduce is replaced rather than drawn.** The width of a run's
   text is measured against the profile's pinned model and compared with the cell span the session
   gave it. A disagreement means the text cannot be placed at canonical positions, so the span is
   filled with spaces and counted.
4. **The coordinate system is established, not assumed.** A frame clears origin mode, the left and
   right margins and insert mode, makes the whole screen the scroll region, and closes any hyperlink
   it did not open, before its first cell. A destination that was being forwarded the stream a
   moment ago can be in any of those, and each one changes where an absolute address lands, what
   drawing a cell does to its neighbours, or which cells belong to a link. The session's own
   coordinate system is installed after the last row, so a projection that becomes a direct
   presentation leaves the application the terminal it is writing for; a window showing part of the
   grid cannot carry a margin, which is a row of the grid, and reports that instead.

A cluster the window's edge falls inside is never half drawn: it becomes one space for each of its
cells that is inside, which keeps every later cell on its own column. A cursor outside the window is
hidden rather than misplaced, because a person types where the cursor appears to be. What a frame
could not carry is counted rather than hidden: cells outside the window, clusters the edge fell
inside, runs the destination cannot place, soft-wrap markers a drawn row cannot carry, rows the
session had already shortened, the scroll region a window could not carry, and the pending wrap,
which no cursor placement can reproduce.

There is one thing a projection deliberately does not make identical: an indexed colour nothing
overrode. The snapshot carries the session's dynamic colours and every override an application made,
and the renderer installs those; the rest of the 256 come from the destination's own configuration,
which is exactly what a terminal being forwarded the stream would draw them in. Two destinations
with different themes therefore agree about every colour the session set and keep their own for the
ones it did not.

### Bounds

| Bound | Value |
| --- | --- |
| Columns | 1 to 2,048 |
| Rows | 1 to 1,024 |
| Cells | 1 to 262,144 |
| One control sequence's retained bytes | 256 |
| One cell's content | 64 bytes |
| In-memory historical rows | 8 MiB per session |
| Distinct hyperlink targets | 4,096 held at once |
| One hyperlink | 2,048 bytes |
| Canonical screens, metadata and per-cell storage | 64 MiB per session |
| History page | 1,000 rows and 1 MiB |

The three geometry constraints apply at the same time. The independent maxima are not valid
together: 2,048 columns is allowed, 1,024 rows is allowed, and 2,048 by 1,024 is 2,097,152 cells and
is refused. Validation uses checked multiplication and happens before any allocation, and a refusal
names the constraint it hit and returns `INVALID_ARGUMENT`.

#### The cell maximum is a dimension bound, and the budget decides admission

A geometry inside those three constraints is then admitted against the session budget. The
dimension bound says what a request may ask for; the budget says what this session can be given.
They are different questions, and 262,144 cells is the answer to the first one only.

The worst-case resident footprint of a geometry is what both screen buffers can come to at that
size, and it is reserved before the grid is built. A geometry whose footprint does not fit is
refused with `RESOURCE_UNAVAILABLE`, naming the cells that were asked for, what they would cost and
the budget. The reservation is the whole point of the rule: once a geometry is admitted, text
arriving for its screens is never refused, because the room it needs is already held.

Every figure in the reservation is fixed. None of them is read out of the machine the build ran
on, and the reason is that a footprint decides which geometries a session is given: a model built
on `size_of` would admit a geometry on Linux and refuse the same geometry on macOS, where the
records are larger, and the fixture that records the boundary would only be true of the machine
that generated it. A row record is the case that makes the point. The pinned grid library gives
every row a lock for the application data a front end may attach to it, a `std::sync::Mutex` costs
what each platform decides it costs, and a row comes to 144 bytes on macOS against 136 on Linux
and Windows.

So each figure below is the largest that record is on any supported host, and
`crates/kr-term/src/layout.rs` asserts each one against the type the library really uses. A host
whose records are smaller reserves the figure anyway, which is the safe direction: the session holds
room it never needs and the budget stays one number. A host, a toolchain or a library revision whose
*record* grew past its figure fails to build, rather than silently reserving less than it allocates.

What those assertions establish is the size of each record, and no more. They say nothing about
the room a vector kept after it was shortened, about what an allocator adds around an allocation,
or about anything a record reaches through a pointer and this model measures separately: a cell's
attribute allocation can grow while the cell itself stays the size it was. The limits recorded
below and in the allocation notes still apply.

A row is reserved one cell wider than the geometry, because a wide character written in the last
column overhangs the margin. One cell of one buffer, in reserved bytes:

| Part | Bytes | Why |
| --- | --- | --- |
| The slot the cell takes in its row | 128 | A row holds its cells in one of two forms and changes between them while it is written, so both can be alive at once, each at twice the cells it holds, beside the offset and the wide-cell bit the compact form keeps for each cell |
| Its text | 128 | 64 bytes of content, at twice what it holds, because a row appends to its string |
| Its attributes | 96 | The allocation a cell keeps for colours, underline colour, link handle and image list |
| Its text's heap header | 32 | A cell's text leaves the cell once it reaches the length of a machine word |
| | **384** | per cell, per buffer; **768** for both |

The rest of the reservation:

| Part | Bytes | Why |
| --- | --- | --- |
| Row arrays | 288 a row | The array slot of every row of both buffers, the primary buffer's 3,500 scrollback slots included, at twice the rows they hold |
| The retained rows' account | 16 a retained row | One charge a retained row, in an array beside the rows, at twice the rows it holds. It keeps the room it grew to after eviction gives rows back |
| Row storage | 136 a screen row | What a row allocates for itself before anything is on it: eighty bytes of room for its text, and a header each for the cell offsets and the wide-cell bits. A retained row's own storage is the row cache's to carry |
| Hyperlink envelope | 17,137,960 | 4,096 targets of 2,048 bytes, at twice what they hold, with the table slots and the first node. One envelope holds every link object the grid keeps, on a screen or on a retained row, so a row scrolling off moves no charge |
| Titles and the virtual stack | 50,208 | Ten entries of two 1,024-byte titles, at twice what they hold, the current pair, and the copy of each title the grid keeps |

So an 80 by 24 session reserves 19,765,512 bytes of its 67,108,864, and the default invisible
120 by 40 reserves 22,003,208. A full-width 2,048 by 24 terminal is admitted; so is every grid at
that height, because 2,048 columns is the widest section 8 allows. The largest grid the dimensions
allow, 2,048 by 128, would need 219,785,608 bytes, so it is refused before anything is allocated
for it.

There is no single boundary in cells, because a row costs something of its own: the largest cell
count any shape is admitted at is 1,629 by 39, or 63,531 cells, and 61 by 1,009 is refused at
61,549. The boundary by height is what a client cares about, and
`fixtures/terminal/admission.json` records it: 1,588 columns are admitted at 40 rows and 1,589 are
not; 494 at 128 rows and 495 are not; 251 by 251 is the largest square and 252 by 252 is refused;
60 columns are admitted at the full 1,024 rows.

The historical row cache is not in that figure. Section 8 gives it its own 8 MiB bound beside the
64 MiB session budget, so a session's resident state is bounded by the two together and each is
enforced where it belongs. A title is in the figure twice, because it is held twice: the session
keeps it and so does the grid. Both hold the same string, cut to the same length before the grid
sees it.

A resize goes through the same admission. One that does not fit is refused before the grid is
touched, and the geometry, the reservation and the projection are all unchanged.

A resize that does fit has work to do afterwards. Reflowing into fewer columns builds as many rows
as the text needs, which can be many times the rows the new geometry keeps, and it hands a row of
blanks back whole rather than cutting it to the new width. The alternate buffer keeps no history,
so a shorter geometry leaves it holding rows nothing can reach, and scrolling never drops them:
with no scrollback the library removes exactly as many rows as it adds. None of that is undone on
its own, so the buffer that is showing is brought back to what its geometry holds as part of the
resize. Its row count returns to the screen and its scrollback, the alternate buffer's rows above
the screen are dropped, and a row still holding more columns than the screen has is rebuilt at the
width the screen has. Such a row is blank, so rebuilding it loses nothing that was ever going to be
shown, and rebuilding rather than shortening gives back the room it was holding. The buffer that is
not showing cannot be reached that way, so the same is done for it when the buffers swap.

Until the buffers swap, the rows the buffer that is not showing is still holding are counted where
they are: every row record and every cell slot of both buffers is measured, so a screen holding
more rows than its geometry has, or rows wider than its columns, is reported as holding them rather
than reported as if the geometry had already taken effect.

What a row gave up is given back; what the arrays behind them were holding is not. A vector that is
shortened keeps the room it grew to, and the library offers no way to ask for that room back or to
read how much of it there is, so a session that reflowed into one column keeps an array sized for
the rows that reflow produced until the next reflow builds a new one. That room is bounded by the
geometry the session was admitted at and the rows its cache may hold.

The figures below cannot see two things, then. That room is one. The other is a cell a wide cell
covers: a row is read through the cells it shows, and a column a wide cell covers is not one of
them, so a cell left under a wide one by a scroll that copied it there keeps whatever it held and no
measurement finds it. Both are properties of how the grid library stores a row rather than of what
the session is doing, and both are bounded by a geometry that was admitted.

Restoring the cursor is a little different. When the pinned revision restores a cursor, it clears newline mode and the shift-out selection. A terminal keeps newline mode, and restores the shift the cursor was saved with, in addition to the position, rendition, and char set designations. The session records that shift for the buffer whose cursor is saved. Upon restoration of the cursor, it applies that shift and puts newline mode back as it was, through the same sequences an application would have used.

The historical-row bound is enforced rather than reported. What the retained rows cost is carried,
charged where each row leaves the screen, and when the charge passes the bound the engine lowers the
library's scrollback row count until the older rows are evicted, and until a thirty-second of the
bound is free besides, to reduce how often evictions come, then puts the configured count back, so
the history grows again when later rows cost less. That happens after
every grid mutation, so the bound is enforced where the rows arrive rather than at whichever read
comes next: two rows can carry more than the whole of it. Reading every retained row's cells is a
separate thing, needed for what the hyperlink objects cost. It happens when something asks (a
resize, a full reset, or a swap back to a buffer a resize changed), when a link would not fit the
hyperlink envelope or would need a place in a full table of distinct links, and every 64 reads
otherwise. Settling the screen when the stream goes quiet does not read them, so a session that
settles after every batch of output reads every retained row no more often than one that does not.

Enforcing it needs the primary buffer to be the one showing, because the library drops the rows it
is told to drop as it appends to them and it appends only to the buffer that is showing. Rows can
only join the retained ones by scrolling off the primary screen, which needs it to be showing, with
one exception: a resize taken while the alternate buffer shows reflows the primary buffer too and
can push rows into its history. The measurement follows the primary buffer wherever it is, so the
figure is right and the pressure is reported at once; the rows come back under the bound when the
primary buffer is next shown, which is done at the swap itself rather than at the read after it.

Eviction is one pass and lands under the bound rather than converging towards it. The row count to
keep is read off the rows themselves: the oldest rows are dropped one at a time until the rows still
ahead cost no more than the bound, and that count becomes the library's scrollback size. Each row is
visited at most once. Working the count out from the average cost of a row would leave it wrong
whenever the rows are not all the same size, which is the usual case, and would need a loop with no
proof that it ends.

What the rows cost includes the hyperlinks they hold. Every cell inside a link holds a reference to
the whole link, and the object behind that reference costs far more than its target's characters, so
what is counted is the object: each distinct one on a row, once. Counting only the characters would
let an application hold tens of megabytes inside a budget that said it was using nothing.

Both buffers are measured, because the buffer that is not showing still holds its own: a session
can fill the primary buffer, switch, and fill the alternate one as well. Each distinct link object
is counted once wherever it is held, so a link spanning several rows, or one the pen and a row are
sharing, is not counted again for each place it appears. The link the pen is inside and the links
the two saved cursors carry are counted as well: those are on no row, and a measurement that only
walked rows would report them as free.

What is refused before it is allocated: a geometry that cannot fit, and hyperlinks. A link's cost is
reserved before it is applied, against the hyperlink envelope, and one that will not fit is refused;
refusing one ends the link that was open, because the text that belonged to the refused link must
not end up inside the previous one. What is reserved for a link is at or above what the object turns
out to hold, and a row that is dropped gives nothing back until the objects on it are measured
again, so the reserved figure drifts above the truth while a session prints. A refusal against the
envelope on that figure would refuse a link the session has room for, so the objects are measured
first, before anything is charged for the link being admitted: a measurement replaces the account
with what the grid is holding, and the object this link is for is not on a row yet. The other two refusals need no measurement, because neither is against what the session holds: a link longer than one link may be, and a parameter field arriving with no target. A table already holding as many distinct targets as a session keeps is measured first as well. The table lists the links the grid still holds, so a link whose last cell has scrolled out of the history is removed from it when the objects are read. The reading happens once a read: a read that carries a flood of links the session has no room for walks the rows once, not once for each link. A link with parameters and no target is refused the same way:
that is a close, and keeping its parameters would let an application hold a session's worth of
identifiers in links nothing can follow. Two links to one target are two ranges when their parameters differ, and a restoration opens each with the parameters it had. A cell that reaches its content bound drops the marks past
it.

Nothing else is refused. Text, titles and the rows that scroll off all draw on room the geometry
already reserved, so an admitted session can fill its screens, set a title as often as it likes and
push its stack to the bound without meeting a refusal. Rows that scroll off the screen are charged
to the historical cache where they join it, and the cache is brought back under its bound there
rather than at the next measurement: two rows can carry more than the whole of it. A resize moves
rows between a screen and the history, and the two are charged to different bounds, so both are
measured again at the resize.

**What the retained rows cost is carried, not measured.** A row is charged once, where it leaves
the screen, and gives its charge back once, where it is dropped; the running figure is what
`CanonicalGrid::history_bytes` reads, in one read however long the history is. Which rows joined
and which were given up comes from the two ends of the retained range, so a row that arrives while
the library drops an older one is still counted, and each row that joined is reached by its own
index rather than by walking to it.

Nothing on that path reads a row that has already been charged, and nothing needs to. What a row
costs is its cells, the text they hold and the allocations they keep, and once the library has
compressed a row for the scrollback none of those three changes. The library does still touch a retained row: a
palette change and a buffer switch stamp a sequence number on one, so a client repainting knows
what moved. A sequence number is not in the charge, so the charge is the same afterwards. What does
change a charge is a rewrite, and there is one: a resize reflows the retained rows, joining and
splitting them, and cutting a row to a narrower geometry rewrites it. That says so, and the account
is built again from the rows themselves. An erasure needs no rebuild, because it changes no row: it
drops the oldest rows, and their charges come off the front where the account already gives back
the charges of rows the library drops.

One thing does read every retained row: what the hyperlink objects cost. An object is shared, so it
has to be found wherever it sits and counted once, and a row that is not showing can be the only
place one sits. That measurement is not proportional to the reads. It runs every sixty-fourth read,
when the reserved figure says a link's whole charge would not fit, and when something asked for it;
between two of them every link is reserved for where it arrives, so the figure the envelope is
checked against is at or above the truth. A snapshot of the history reads retained rows too, when one is asked for.

Nothing else on the read path reads a retained row's cells. What the session's screens hold is read
from the rows that are showing; what their records cost is read from how many rows there are, which
the library already knows; and what the retained rows hold is carried. The walk that finds the
showing rows still steps over the retained ones, because the library offers no borrow of one row of
a screen that is correct for both halves of the deque its rows sit in, so a retained row costs an
index comparison there and nothing more. `CanonicalGrid::rows_read` counts the rows a measurement
read the cells of, and `a_read_reads_as_many_rows_as_the_geometry_has` holds that a session at its
cache bound reads no more than twice what a session with an empty history reads over the same run.

`CanonicalGrid::measure_history_bytes` is the same figure worked out by walking the rows, and a
test compares the two after every operation of a randomised sequence of prints, resizes, buffer
switches, erasures and evictions. The account's own array is measured too, at the room it is
holding rather than the charges on it. That room is one charge for every row the scrollback may
keep, which is what the geometry reserved for, and the array is brought to it and left there: a row
arriving never allocates, and a row leaving never gives back room the next row would ask for again.
Sizing the room to the charges on it instead would put a pair of reallocations, each copying the
whole history, on the arrival of a single row whenever the rows arriving cost a little more than
the rows they replace.

That is what makes the byte bound affordable. `cargo test -p kr-term --release --test perf` asserts
two things about it: the rate on a stream that scrolls, and that a read behind a full cache costs
what a read behind an empty one costs.

Eviction reads the same figures. The rows to give up are chosen by what each one costs, oldest
first, until what is left costs no more than the bound, so one pass lands under it rather than
converging towards it, and no cell is read to decide. A row count worked out from the average cost
of a row would land on the wrong side of the bound whenever the rows are not all the same size,
which is the usual case.

Where a reservation and a measurement look at the same thing, the reservation is the larger. Both
work a link's parameter table out through the same rounding, from the separators the parameter field
carries on one side and the room the table ended up with on the other; a string is reserved at twice
what it holds, which is the most a doubling allocator keeps for it; and a cell is reserved for every
column it can cover.

What a measurement counts is what the grid is holding rather than a figure standing in for it: a
link's parameter table as it is allocated rather than as many entries as it has, each key and value
at its capacity, the first node the link table opens, the allocation a cell keeps for the colours,
underline colour, link handle and image list that the packed form on the cell cannot hold, counted
for every column the cell covers, the header a cell's text keeps once it has left the cell, and the
room the title stack grew to rather than the entries left on it. Counting only characters would
report a screen of coloured, linked cells as costing what a screen of plain ones costs.

Every measurement is compared with the reservation made for it. `SessionBudget::excess` is what the
measurements found beyond their reservations, and `SessionBudget::committed` is the reservation
plus that, so what a session reports is never below what its measurements found. At a settled
geometry the excess is zero, including on both buffers filled with the most expensive cell there
is, and the tests assert so where each rule is proved. It goes above zero while the buffer that is
not showing is still holding rows a shorter geometry left it, which lasts until the buffers swap.
What the measurements cannot see at all is the room a shortened vector keeps, described above.

What the budget records for the row cache is what the rows actually cost, not what they are allowed
to cost. Recording the bound instead would make a session that is over its cache look exactly like
one that is at it, and the most important reading is the one taken while the cache is too big. While
eviction catches up, `FeedOutcome::resident_pressure` says so on every feed. It is a degradation
rather than a failure, and it is reported there rather than only as a diagnostic, because
diagnostics are rate limited and this is the one a caller must not miss.

A control-sequence parameter is clamped to 65,535 before it reaches the grid. A parameter is a
repeat count, a column or a tab stop, and the grid is at most 2,048 by 1,024, so a larger value
cannot mean more work anyone wants done. A reducer that loops once per unit would happily try:
`CSI 4294967295 I` is five bytes of input and billions of iterations.

## The pinned terminfo database

The managed environment supplies its own `xterm-256color` database rather than trusting whatever the
host has installed. The same table answers XTGETTCAP, so an application that reads a capability and
an application that asks for it over the wire get the same answer.

The database is the ncurses `xterm-256color` entry with these deliberate differences:

| Change | Capability | Why |
| --- | --- | --- |
| Removed | `mc5i`, `mc0`, `mc4`, `mc5` | kr-vt/1 has no printer |
| Removed | `meml`, `memu` | Memory lock has no class in this profile |
| Removed | `Setulc` | The underline colour uses an SGR 58 sublist the canonical grid does not implement |
| Rewritten | `is2`, `rs2` | The reset strings no longer touch DEC private modes 3 or 4; neither is tracked |
| Rewritten | `u8` | States the DA1 reply the broker actually sends |
| Rewritten | `kbs` | The client's key encoder sends DEL (0x7f) for Backspace, not BS (0x08) |
| Rewritten | `smkx`, `rmkx` | The setting string selects the application cursor keys (DEC mode 1) and the resetting string resets them, and neither changes any other mode, keypad or keyboard state (the `modifyOtherKeys` level and the Kitty flags), whatever value those have; the stock strings also set and reset the application keypad, whose key forms no entry names |
| Removed | `kent` | The stock `ESC O M` is what the keypad's Enter sends in the application keypad, which `smkx` does not select; the client's key encoder has no application-keypad spelling and sends the ordinary Return for it |
| Added | `Tc`, `RGB`, `setrgbf`, `setrgbb` | The profile declares truecolour |
| Added | `BE`, `BD`, `PS`, `PE` | The profile supports bracketed paste |

Every advertised capability has a class, is examined, and has to equal the code that owns its
bytes. Where an entry and its owner differ, the entry changes and the owner stays: the database
describes what this terminal sends.

Every advertised output capability is expanded, lexed, and has to land in a class the profile
supports, produce actions the canonical grid recognises, *and* survive the policy layer. Each half
catches a different inconsistency. A capability can lex into a perfectly ordinary control sequence
the grid does not understand; it can also lex and adapt cleanly and still ask for something the
policy layer refuses, which is the same inconsistency as advertising an `X`.

A parameterised capability is a small program, not a template, so the check runs that program. Each
entry carries representative `arguments` and the expansion is computed from the capability's own
value, with a terminfo parameter machine that implements the stack, the arithmetic, the conditionals
and the printf conversions. A sample written out by hand can drift from the value it claims to
illustrate, and a drifting sample proves the wrong thing. The
expansion each entry produced is in the fixture. That is the `coverage` section of
`fixtures/terminal/terminfo-xterm-256color.json` and the test
`every_advertised_capability_has_a_class`.

An input, report or data capability does not appear in the application's output stream, so the class
table has nothing to say about it. Its class is its kind, and the code that owns its bytes decides
what it has to equal. The rule is by name, not a list of entries:

| Class | Entries | Owner | The entry has to equal |
| --- | --- | --- | --- |
| `key` | The navigation, editing and function keys, `kmous`, `PS` and `PE` | The client's key encoder, under the ordinary encoding with application cursor keys, which is the mode `smkx` sets | The bytes the encoder sends for the key the name gives: `k` and a base key with a modifier digit of 3 to 7 (none is Shift), `kf1` to `kf63` as F1 to F12 with Shift, Control, Shift and Control, Alt, and for 61 to 63 Shift and Alt, and the plain names. `kmous` is the first three bytes of a mouse report in the original form, and `PS` and `PE` are the bytes `paste` puts before and after a bracketed text |
| `reply` | `u6`, `u8` | The engine's own answer | `u8` is the reply to the query `u9` expands to, and `u6` is the reply to the query `u7` expands to at a cursor position the check sets, beside the entry's pattern filled in for that position. The `u6` value is the pattern that a program reads the reply by, not a program that prints it (it never pushes a parameter), so the check fills in its row and column slots itself, requires both of them, and records the filled-in pattern as the entry's expansion |
| `table` | `acsc` | The line-drawing set that `smacs` designates, which the grid library draws | Each pair's second character, the one the terminal is sent, draws one glyph that is not the character itself, and that glyph is the one the set draws for the pair's first character, the curses name an application asks for; a table that exchanges two names does not equal it |

The record of each of these entries holds the class, the owner's bytes (or, for `acsc`, the glyph of
each pair) and whether the entry equals them, in the `class`, `owner` and `supported` fields of the
fixture. The tests are `every_entry_of_the_database_has_a_class_and_is_examined`,
`every_input_entry_equals_the_clients_key_spelling`, `the_report_entries_equal_the_engines_replies`,
`the_line_drawing_entry_equals_the_engines_set` and
`the_mode_strings_select_and_reset_only_the_cursor_keys`. A name that no rule knows is not examined
and is not covered. The description does not select the application keypad, so an application that
selects it by itself gets its terminal's own codes on a raw path and the numeric forms from the
companion. An attach writes the session's keypad state (`ESC =` or `ESC >`), whether it is direct,
with the restoration that the worker writes at the join, or projected, with the painter, so the
keypad state that the person's terminal had before does not carry over. A program that selects the
keypad through `smkx`, or through a multiplexer that uses `smkx`, gets, under the ordinary encoding,
the numeric keypad, because `smkx` does not select the application keypad, and cannot tell the
keypad's keys from the main keys.

Features negotiated outside terminfo, such as synchronised output through DEC mode 2026, still need
their own profile capability. There is no terminfo capability for them, and there is no implicit
support either.

### The compiled file

`terminfo::compiled` writes the same data as the binary file that a terminfo library loads.
`terminfo::write_database` writes it into a directory in the layout a terminfo library expects, and
`kr-release terminal` calls it to put the database in a release tree as `share/terminfo/`. The fixture
file carries the bytes, so a change to any capability changes the fixture in the same commit.

The file is the legacy format, meaning that it has a header, a names line, and tables for the
predefined boolean, number and string capabilities, followed by an extended section for the
capabilities a library does not predefine (`Tc`, `RGB`, `BE`, `BD`, `PS`, `PE`, the modified-key
strings and the rest). A library that predates the extended section stops at the size the header
gives. The format ends at 4096 bytes: the pinned entry takes about 3,500, and the compiler refuses a
larger one rather than write a file an older library cuts short. In addition, all numbers in this
format are 16 bits wide, so no value can be above 32767, and the compiler refuses one that is. This
is why, for instance, `pairs` is 32767 here when a recent stock entry says 65536, which needs the
32-bit format that ncurses before 6.1 cannot read. The entry is stored under two directory names,
`x/xterm-256color` and `78/xterm-256color`, because a library names the directory after the first
letter or, when it is built for a case-insensitive file system, after that letter's code in hex, and
macOS's own library does the second.

The bytes are checked against the host's own tools, not only against this crate's reader. On macOS
(the system's ncurses 6.0 and Homebrew's 6.6) and on Linux (ncurses 6.6), `infocmp -x -A` reads back
every boolean, number and string the data holds, and `tput` reads the same values by name. `tic -x`,
given the source `infocmp` prints for the entry, writes the same bytes. Every string equals the
answer to the XTGETTCAP query for the same name, and a capability edited in one place fails all
three comparisons.

### Selecting it

When a session's shell is started, the worker writes the database to `terminfo/<digest>` in its
state directory, where the digest names the compiled bytes. This means that a worker of a build
whose data differs never rewrites another build's directory: it writes one of its own, and a session
an older build started keeps reading the database its own engine answers capability queries from. A
directory that already holds the current bytes is left alone, and a file is replaced whole, so
workers of several sessions can write at once and none reads a partial file. The session's
`TERMINFO` names that directory.

This means that if you run `tic` in a session it writes into the same directory, because `tic`
writes where `TERMINFO` points. To add an entry for yourself you should compile it with `tic -o
"$HOME/.terminfo"`, since the library finds it there after the private directory. A file `tic`
writes into the private directory stays for the sessions of the same build, and a recompiled
`xterm-256color` there is replaced with the pinned file the next time a session starts.

The library reads `TERMINFO` first, then `$HOME/.terminfo`, then each entry of `TERMINFO_DIRS`, then
its compiled-in directories. Since the private database comes first, it answers `xterm-256color`. A
creator's own `TERMINFO` and `TERMINFO_DIRS` are neither dropped nor obeyed: the creator's
`TERMINFO` goes at the front of `TERMINFO_DIRS`, which keeps its place in the search after
`$HOME/.terminfo`, and both values are reported as an override. A creator's directory still serves
the terminal names the private database has no entry for.

The worker writes one line to its own log for each session: the private directory and which of the
creator's variables it kept, for example `terminfo: private database <directory>; the creator's
database directories (TERMINFO) follow it`. The line names the variables and never what they hold. A
worker that cannot write the database says why on the same line, and the creator's variables stay
exactly as the creator set them, so that session reads whatever database its creator's search and
its host provide, which may not be a stock one. A Windows host has no terminfo library for a shell
to consult, so nothing is written or set there.

### Multiplexers inside a session

A multiplexer started inside a session reads the private database for the outer terminal. With tmux
3.6 on Linux and 3.7 on macOS, every capability tmux lists for the outer terminal that the database
also has takes the database's value. The exceptions are the ones tmux sets by its own rule whatever
the database says: the cursor style (`Se`, `Ss`), the underline styles (`Smulx`) and the colour
forms (`setrgbf`, `setrgbb`). tmux reads `Tc` and `RGB` from the database. It gives the applications
inside it its own terminal name, `TERMINFO` still points to the private directory, and it leaves
`TERM` and `TERMINFO` in the outer session unchanged.

tmux also writes DEC private modes 2031 and 7727 to any terminal whose name begins with `xterm`. The
profile has no class for either, so the engine consumes them and counts them as unclassified
sequences. No capability in the database names them, so they come from tmux and not from what the
database advertises.

### SSH into an unmanaged host

`ssh` only passes the `TERM` name, not `TERMINFO`, so a shell on a host that is not a KalaReach
environment reads that host's own stock `xterm-256color`. That is the baseline, and a private
KalaReach terminal name is not assumed to exist there. A remote KalaReach environment supplies its
own qualified database.

What the two share is that an application writes the same sequence for every output capability that
the private database has and a stock one has. What a stock database lacks depends on its release. It
lacks `Tc` and `RGB`, the truecolour flags, on every release checked. On ncurses 6.6 it also lacks
`Smulx` (styled underlines) and `setrgbf` and `setrgbb` (colour forms), and on macOS's system
database, which is older, it also lacks `BE`, `BD`, `PS`, `PE` (bracketed paste) and `smxx` and
`rmxx` (strike-through).

A stock 6.6 entry also names keypad and mouse capabilities that the private database leaves out,
such as `ka1`, `kpADD` and `XM`, and a boolean `XF` for focus events. Nothing in the profile depends
on them.

Other differences are deliberate: the reset strings `is2` and `rs2` leave DEC modes 3 and 4 alone,
the keypad-transmit pair `smkx` and `rmkx` leaves the application keypad alone,
the device-attributes report `u8` states the reply the broker sends, and the printer, memory lock
and `Setulc` capabilities are absent because the profile has no class for them. The cursor style
reset `Se`, the alternate screen pair `smcup` and `rmcup`, and the full reset `rs1` are what an
earlier stock release had. A test compares the two databases on the host running it, so a stock
release that adds a difference fails there and has to be answered here.

## Probes

A probe is a short, bounded, synchronous conversation with the terminal a person is sitting in front
of. It happens once, before the application gets any input, and everything about it is designed so
that no answer can arrive later and be mistaken for something the person typed.

Every answer is checked against the form it should have before it is recorded. A device-attributes
reply names at least one attribute, a mode report carries one of the five defined statuses, a
keyboard reply carries flags the profile advertises, and a version reply is not empty. A reply that
does not fit its form is not an answer, so the question stays unanswered and the attach fails: a
capability record built from a reply nobody can read outlives the attach that built it.

`PROBE_SET` lists the questions this build's own profile asks: terminal identity, foreground,
background, Kitty keyboard flags, synchronised output, and then primary device attributes. A caller
may ask any subset of `ProbeItem`, which also carries the `modifyOtherKeys` level. DA1 is last
because every qualified terminal answers it and answers it last, which makes it the terminator: once
it arrives, every earlier answer has either arrived or is never coming.

A reply to something the caller did not ask is still recorded. A terminal that volunteers one has
told the truth about itself either way, and this is how the command learns the optional state of a
terminal it cannot require an answer from: `kr attach` requires only the terminator, writes the rest
of the questions ahead of it, and records whatever came back. What a terminal chose not to answer is
absent rather than assumed, and nothing is installed on its behalf.

A caller passes the questions its qualified profile actually requires, and DA1 is appended whether
or not it asked. **Every question the probe asks must be answered.** Silence is not evidence: a
terminal that ignores a question may be an old build, a multiplexer in the middle, or a terminal
that would have answered a moment later. Treating silence as "this feature is absent" writes a
capability record from an absence of information, and the record then outlives the attach. So the
attach fails with `TERMINAL_PROBE_FAILED`, and that terminal belongs on the `--no-probe` path with a
saved or conservative profile. A profile that does not need a question omits it before anything is
transmitted, which is the correct way not to ask.

The whole exchange has one second. A missing terminator fails the attach with
`TERMINAL_PROBE_FAILED`, restores the outer terminal's modes and reports the failure. It never gives
up silently and starts forwarding on the same stream, because a late answer on that stream would
reach the application as keystrokes.

After a failure that stream is not clean any more. Retrying needs a fresh input context, and
choosing `--no-probe` afterwards does not unsend the questions. `NoProbeProfile` is chosen before
any byte goes out, and it is either a qualified profile saved from an earlier successful probe of
this terminal or the conservative projected profile, which asks the terminal nothing at all.

### The palette

The session has one palette, and a palette query always describes it. A client's private colour
preferences are never disclosed to the application by accident, and a second attachment from a
differently themed terminal does not silently change what the application believes the background
is.

Where the palette came from is recorded, because "the user's terminal told us during the probe" and
"the profile default" are different facts and the session has to be able to say which. The sources
are the profile default, a client preference shared during the probe, the light or dark preset
chosen for a no-probe or invisible creation, and an authorised explicit change made later.

The provenance travels with every snapshot and with any delta that moves the palette, so a client
can say where the colours it is drawing came from. It is fixed at creation: the choice is made
before the session has produced anything, and an attachment joining later is shown the session's
palette rather than its own. Attachment succession therefore changes neither the colours nor their
source, and a second attachment from a differently themed terminal is shown what the first one was.

`session.create` is where the choice is made. Its `palette` field names either a preset,
`{"preset": "light"}` or `{"preset": "dark"}`, or the colours a client learned from its own bounded
probe of the terminal the person is sitting at, `{"probe": {"foreground": …, "background": …}}`. A
request whose `palette` is null takes the profile default; the field is always present. The host
carries the field to the worker in the launch specification and applies it between opening the
session and starting its shell, which is the only moment it can be applied truthfully: the first
byte the shell writes is already a screen somebody could be looking at, and a palette chosen then
would be a change rather than a provenance.

An invisible creation cannot name probed colours. It has no terminal, so a provenance recorded as a
client's measurement would be a measurement nobody took; the host refuses it with
`INVALID_ARGUMENT` before it reserves anything, and such a session selects a preset instead. After
creation this path is closed: the seam refuses a palette once the session has produced anything,
and moving a live session's colours is a different thing altogether: an authorised, explicit
palette change, which carries its own right and broadcasts the new canonical state.

## Diagnostics

Diagnostics are status and events. Nothing here writes into the application's output stream or
paints over a running full-screen program.

An `X`-class sequence in a tight loop would otherwise produce one diagnostic per iteration, so each
kind is rate limited to one per second and the suppressed count travels with the next one that gets
through. A suppressed diagnostic is still counted, because "this happened 40,000 times" is the
interesting part.

## Physical terminals compared with the grid

Direct mode hands a physical terminal the session's own bytes, so it holds only where the terminal
puts its cursor where the canonical grid does. `kr-term-probe` measures that. It runs in the window
it is started in. For each of the 136 steps, it writes a full reset, the bytes for the step, a
request for the cursor position and a request for the primary device attributes. The answer is then
compared with the cursor a canonical grid of the same size holds after the same bytes. The steps
involve cursor addressing, delayed wrap at the last column, scroll regions and left and right
margins, tabs, backspace at the edges, wide characters, combining marks, emoji sequences,
ambiguous-width characters, the alternate screen and the control characters that move the cursor.
Each answer is read until the reply to the primary device attributes (that is always the last
reply), so a terminal that ignores the position report is recorded as silent and not taken for one
that answers wrongly. A read is bounded to ten seconds and 64 KiB. If the reply to the primary
device attributes does not arrive, the run stops at that step and says so in the record, because an
answer still on its way would be taken for the next step's.

Each run writes a record to `fixtures/terminal/physical/<terminal>-<version>.json`. It holds the
launcher's own reading of the application (its bundle, its version, its profile settings and the
environment its window started programs with), the terminal's answers to the version query and the
device attributes, and for every step the bytes, the terminal's position, the grid's and whether
they agree. A record names programs and application bundles and holds no home directory or session
identifier: the programs the window descends from appear by name alone, a home directory that begins
a path is written as `~`, and `STY`, `TMUX` and `TMUX_PANE` are recorded as set or unset. A test
holds each record to the corpus and to the grid as it is now, so a change to either has to arrive
with a new record.

Two terminals were measured on macOS 26.6 (`arm64`), each in a window it opened for a script the
test made, with no Apple Event sent:

| Terminal | Version | Window | Steps | Agree | Differ | Silent |
| --- | --- | --- | --- | --- | --- | --- |
| Terminal.app | 2.15 (470.2) | 80 by 24 | 136 | 115 | 21 | 0 |
| iTerm2 | 3.7.1 | 179 by 37 | 136 | 122 | 14 | 0 |

Every step where either terminal differs is in the table. Each cell shows where the grid put the
cursor, and, in bold, where the terminal did, as row and column; `agrees` means the two match. In
the bytes, `a×columns` is the letter `a` written once for each column of the window, and `<columns>`
and `<rows>` are the window's size. A difference is a finding, not a fault in either side. The grid
changes only where it left its own edge, as in the step described below the table.

| Step | Bytes after a reset | Terminal.app 2.15, 80 by 24 | iTerm2 3.7.1, 179 by 37 |
| --- | --- | --- | --- |
| `addressing.save-and-restore-csi` | `\e[5;6H\e[s\e[1;1H\e[u` | 5;6 / **1;1** | agrees |
| `autowrap.pending-then-left` | `a×columns\e[D` | 1;79 / **1;80** | 1;178 / **1;179** |
| `autowrap.pending-survives-erase-line` | `a×columns\e[Kb` | 2;2 / **1;80** | agrees |
| `autowrap.pending-survives-save-and-restore` | `a×columns\e7\e[H\e8x` | 2;2 / **1;80** | 2;2 / **1;179** |
| `autowrap.last-row-scrolls` | `\e[<rows>;1Ha×(columns+1)` | 24;2 / **24;80** | agrees |
| `autowrap.insert-mode-at-the-edge` | `\e[4h\e[1;<columns>Hxy` | 2;2 / **1;80** | agrees |
| `margins.reverse-index-at-the-top-of-the-screen` | `\e[5;10r\e[1;3H\eM` | 1;3 / **24;3** | agrees |
| `margins.down-stops-at-the-bottom-margin` | `\e[5;10r\e[6;3H\e[99B` | 10;3 / **24;3** | agrees |
| `margins.up-stops-at-the-top-margin` | `\e[5;10r\e[8;3H\e[99A` | 5;3 / **1;3** | agrees |
| `margins.left-and-right-margins-wrap` | `\e[?69h\e[5;20s\e[1;5H01234567890123456789x` | 2;10 / **1;26** | agrees |
| `margins.left-and-right-margins-clamp` | `\e[?69h\e[5;20s\e[1;7H\e[99C` | 1;20 / **1;80** | agrees |
| `margins.return-goes-to-the-left-margin` | `\e[?69h\e[5;20s\e[1;9H\r` | 1;5 / **1;1** | agrees |
| `wide.wide-character-one-cell-from-the-edge` | `a×(columns-1)\u{3042}` | agrees | 1;179 / **2;3** |
| `wide.wide-character-two-cells-from-the-edge` | `a×(columns-2)\u{3042}` | 1;79 / **1;80** | 1;178 / **1;179** |
| `combining.at-the-start-of-a-line` | `\u{0301}` | agrees | 1;1 / **1;2** |
| `combining.devanagari-conjunct` | `\u{0915}\u{094D}\u{0937}\u{093F}` | 1;3 / **1;4** | 1;3 / **1;4** |
| `combining.zero-width-space` | `a\u{200B}b` | 1;3 / **1;4** | 1;3 / **1;4** |
| `combining.zero-width-joiner-between-latin` | `a\u{200D}b` | 1;3 / **1;4** | agrees |
| `combining.soft-hyphen` | `a\u{00AD}b` | 1;3 / **1;4** | agrees |
| `emoji.text-default-with-emoji-selector` | `\u{2764}\u{FE0F}` | agrees | 1;2 / **1;3** |
| `emoji.keycap-sequence` | `1\u{FE0F}\u{20E3}` | 1;2 / **1;3** | agrees |
| `emoji.regional-indicator-pair` | `\u{1F1FA}\u{1F1F8}` | agrees | 1;3 / **1;5** |
| `emoji.two-flags-back-to-back` | `\u{1F1FA}\u{1F1F8}\u{1F1EC}\u{1F1E7}` | agrees | 1;5 / **1;9** |
| `emoji.joined-family` | `\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}` | 1;7 / **1;9** | 1;7 / **1;3** |
| `emoji.joined-family-then-ascii` | `\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}a` | 1;8 / **1;10** | 1;8 / **1;4** |
| `emoji.emoji-one-cell-from-the-edge` | `a×(columns-1)\u{1F600}` | agrees | 1;179 / **2;3** |
| `alternate-screen.save-and-restore-by-mode` | `\e[5;6H\e[?1048h\e[1;1H\e[?1048l` | 5;6 / **1;1** | agrees |
| `controls.line-feed-mode-adds-a-return` | `\e[20habc\n` | agrees | 2;1 / **2;4** |

Only the cursor report was measured. It does not show whether a wrap is pending at the cursor, what
is on the screen, or how a region scrolled, and a step that leaves the cursor in the same place can
still leave a different screen. Two steps that ask whether a pending wrap survives an operation
(`autowrap.pending-survives-erase-line` and `autowrap.pending-survives-save-and-restore`) end with a
character written afterwards, so the cursor shows where that character went.

An absolute column past the right edge in `CSI H`, `CSI f` or `CSI G` leaves the cursor on the
last column in the grid and in both terminals (`addressing.clamps-to-the-corner`).

On other steps both terminals answer alike and the grid differs. A wide character that ends exactly
at the last column leaves the grid's cursor one column short of the last, where both terminals
answer the last (`wide.wide-character-two-cells-from-the-edge`). The pinned terminal library leaves
the cursor on the character's first cell there, and the grid reports the library's column. A
cursor-left after a full row moves the grid's cursor and neither terminal's, and neither restores a
pending wrap with `ESC 8`, which the grid does, as xterm does. A zero-width space and a Devanagari
conjunct take a cell more in both than the grid's width model gives them. Here the two terminals
agree with each other and the grid is the one apart. Which of them is right is a question for the
profile, and the records do not decide it.

Terminal.app alone differs on the save and restore forms `CSI s`, `CSI u` and mode 1048, on left and
right margins (mode 69), on cursor movement inside a scroll region, on reverse index at the top of
the screen when a region is set, on a wrap on the last row and in insert mode, on the zero-width
joiner, the soft hyphen and the keycap sequence, and on erase in line while a wrap is pending. There
it clears the pending wrap, so the next character lands on the last column and the grid's goes to
the next row.

iTerm2 alone differs on a wide character or an emoji one column from the edge, which it wraps as
xterm does where the grid and Terminal.app leave it on the last column. It also differs on a
combining mark at the start of a line, which it gives a cell of its own, and on the emoji
presentation selector, which makes U+2764 two cells. It draws regional-indicator pairs and flags
four cells wide where the grid and Terminal.app draw two. It draws a joined family as one cluster of
two cells where the grid gives six and Terminal.app eight. And it does not apply line-feed mode.

The remainder of the matrix in section 27 (Ghostty, WezTerm, VS Code's terminal, a VTE terminal and
Windows Terminal) has not been compared with the grid here. `QUALIFIED_TERMINALS` stays a list of
`TERM` names the client reports: a `TERM` names an entry, not a build or a configuration, and these
records show that two builds that both report `xterm-256color` disagree with each other and with the
grid on rules a direct attachment depends on. A Windows console that sets no `TERM` declares
`windows-console`, which is not on the list, so it is always shown a viewport. What the restoration
asks of each terminal on the list is in "The terminals the host hands the stream".

### The terminals the host hands the stream

A restoration asks three things of a terminal. The first is the plain state its screen is drawn
under, which the restoration writes: the cursor hidden, the plain rendition, no open link, origin
mode and left and right margins off, the whole screen as the scroll region, ASCII in `G0` and `G1`
with `G0` in use, the default cursor shape, the cursor at home, and autowrap and reverse video as
the session has them. The second is to save the cursor with `ESC 7` and give it back with `ESC 8`,
in one slot for each buffer or in one slot for both. The save keeps the position, the rendition and
the character sets on all eight terminals, and origin mode on all of them but Alacritty, foot and
GNU screen. kitty also keeps autowrap and reverse video in it, which is why the plain state sets
them first. The third is that the switch to the alternate buffer through `?1049` either works or
does nothing. The restoration asks nothing of a soft reset, which the eight terminals on the list
handle in five different ways.

The table says what each terminal does, at which version, and how that was established. xterm 412,
tmux and GNU screen were run. Each was sent the restoration's bytes after the things an earlier
application leaves in a terminal (origin mode inside a scroll region, DEC line drawing in both
character sets, a pen, a link, insert mode and a saved cursor in each buffer), starting on either
buffer, and then a probe that moves the cursor, restores the saved cursor, draws a character or
scrolls. Seven screens were restored this way, each drawn as the whole screen and as the live screen
alone, which leaves out the rows of the buffer that is not showing. Each terminal was then read back
for a fixed set of things. xterm gave the cursor position, the origin, insert and cursor-visibility
flags, the scroll region and the rendition, and no text. tmux gave the cursor position, its own
state fields (origin, alternate screen, cursor visibility, insert, autowrap, keypad and scroll
region) and the screen with its attributes. GNU screen gave the cursor position and the screen text.
Each result was compared with what the same terminal held when the same bytes reached it clean. The
terminal library of Alacritty was run the same way without a window. It gave the cursor position,
the flags of the pen and whether it holds a link, the position of the saved cursor of the buffer
that shows, five mode flags (origin, alternate screen, cursor visibility, insert and autowrap), the
character of every cell, and the flags of every cell that is not blank and whether it holds a link.
xterm, and the library on the five screens that do not use mode 1047, which Alacritty does not
implement, were also compared with what they held after the session's own output, and held the same.
kitty, WezTerm, foot and Ghostty were read at the release named, and the table gives the file and
line. A name on the list is still the client's claim about which terminal it is, so none of this is
a measurement of every build.

| `TERM` | Version | What a soft reset (`CSI ! p`) does | Saved cursor, and `?1049` | Established by |
| --- | --- | --- | --- | --- |
| `xterm-256color` | xterm 412 | Resets origin mode, the scroll region, the character sets and `modifyOtherKeys`, and saves a fresh cursor in the buffer that shows | One for each buffer. `?1049h` saves in the buffer that shows, then switches and clears; `?1049l` switches and restores the primary buffer's | Run on the build box. `charproc.c` 7732-7741, 14398-14420, 14548-14562; `cursor.c` 398-421 |
| `xterm-kitty` | kitty 0.49.2 | Resets modes (origin mode included), the scroll region, the character sets, the link and the palette, empties both buffers' keyboard stacks and drops both saved cursors | One for each buffer, which also holds autowrap, reverse video and origin mode. A restore puts back the autowrap and reverse video the restoration saved, which are the session's at that time, where the canonical screen leaves both alone. They differ only when an application changes either one after the restoration and then restores a cursor it did not save again. `?1049h` acts only from the main buffer and `?1049l` only from the alternate one | Source. `kitty/screen.c` 209-259, 1940-1962, 2037-2043, 2614-2626, 2706-2718; `kitty/vt-parser.c` 1432-1443 |
| `wezterm` | WezTerm 20240203-110809-5046fc22 | Resets the pen (its link included), origin mode, both kinds of margin, the character sets, the keypad and `modifyOtherKeys`, drops both saved cursors and returns to the primary buffer; leaves the keyboard stack | One for each buffer. `?1049h` acts only from the primary buffer and `?1049l` only from the alternate one | Source. `term/src/terminalstate/mod.rs` 1254-1280, 1884-1900, 2594-2637 |
| `alacritty` | Alacritty 0.17.0 (vte 0.15.0) | Ignored | One for each buffer. `?1049h` acts only from the primary buffer, saves the cursor there and clears the alternate buffer; `?1049l` swaps back | Run (the terminal library, without a window) and source. `alacritty_terminal/src/term/mod.rs` 714-738, 1619-1632, 1946-1950; `vte/src/ansi.rs` (vte 0.15.0) 1558-1768 |
| `foot` | foot 1.28.0 | Resets modes, the scroll region, the character sets, the keyboard stack, `modifyOtherKeys`, the title stack and the title, and leaves the alternate buffer; leaves origin mode and both saved cursors as they were | One for each buffer, with the saved character sets shared. `?1049h` acts only from the primary buffer and `?1049l` only from the alternate one | Source. `terminal.c` 2100-2148, 3273-3295; `csi.c` 344-348, 498-533, 1862-1865 |
| `ghostty` | Ghostty 1.3.1 | Ignored | One for each buffer. `?1049h` saves the cursor even from the alternate buffer and clears it; `?1049l` restores the primary buffer's, even from the primary buffer | Source. `src/terminal/stream.zig` 1578-1581; `src/terminal/Terminal.zig` 1089-1137, 2962-3028 |
| `tmux-256color` | tmux 3.7c and 3.6 | Ignored | One for each pane, shared by both buffers. `?1049h` and `?1049l` save and restore the cursor and pen in fields of their own, and `?1049l` restores them even when the pane is not on the alternate screen | Run (3.7c on macOS, 3.6 on Linux). `input.c` 340-341, 833-856; `screen.c` 676-738 |
| `screen-256color` | GNU screen 5.0.2 and 4.09.01 | Ignored | One for each window, shared by both buffers, with origin mode not saved. `?47`, `?1047` and `?1049` do nothing unless `altscreen on` is set, and it is off by default | Run (5.0.2 on macOS, 4.09.01 on Linux). `src/ansi.c` 53, 729, 844-1201 (no arm for the `!` intermediate), 1144-1171, 1447-1470; `src/process.c` 4294 |

Lines are those of the first version named in the version column, and the xterm lines are those of the 412 source.

The restoration writes its state itself because the terminals do not agree on the soft reset.
Alacritty, Ghostty, tmux and GNU screen ignore it, and a restoration that left origin mode, the
scroll region, the character sets or the saved cursors to it drew into whatever an earlier
application had left there. foot leaves origin mode and its saved cursors as they were. kitty and
foot empty the keyboard stack and foot also empties the title stack, and xterm, foot and WezTerm
reset the `modifyOtherKeys` level. Those belong to the person's other programs, and a restoration
has no business changing them. On every terminal that was run, what the restoration leaves is the
same whatever the terminal held before it, as far as the probes read it back. State the profile does
not track stays as an earlier application left it. WezTerm's bidirectional mode and the character
protection of xterm and Ghostty are two. The soft reset of xterm and WezTerm would clear them, and
would clear the person's own state with them.

The sequence that sets left and right margins, `CSI Pl;Pr s`, is also a cursor save on four of the
eight terminals. Alacritty, foot, tmux and GNU screen have no margin mode, and each reads every
`CSI s` as `ESC 7` whatever its parameters, so the cursor goes into the slot that `ESC 7` writes.
kitty ignores a `CSI s` that has parameters. WezTerm, xterm and Ghostty read one as margins once
`?69h` is set and do nothing with it otherwise. The restoration therefore writes `?69h` and the
margins directly after the `ESC 7` that saves the session's cursor, while the state that cursor
holds is still in force. A terminal that reads the margins as a save saves the same cursor again.
Where the restoration installs no saved cursor for the buffer that shows, it writes the plain state,
saves it, and then sets the margins. Written where it was before, after the scroll region had sent
the cursor home, the sequence replaced the saved cursor with the home position and the session's
current rendition, and an `ESC 8` brought that back.

Origin mode is set for the save and put back after it. A cursor saved in origin mode is saved with
`?6h` in force, and once the margins, the rendition and the link are back the restoration writes
`?6l`. Origin mode comes on again only where the session has it on, when the cursor is placed. A
terminal left in origin mode by the save read every absolute address after the restoration relative
to the scroll region, and the cursor and the next lines landed in the wrong rows. The restore
corpus `saved-origin` holds the case: a cursor saved in origin mode inside a scroll region and left
and right margins, origin mode left afterwards, and a second save made with origin mode off. The
harness attaches a terminal at every byte of it and compares the terminal with the session.

The keyboard protocol flags of the buffer that is not showing are not installed. No sequence sets
one buffer's flags or stack without switching to it, so the restoration counts them as state it
carried and did not reproduce. An attachment that has such a count is projected and is not handed
the stream.

tmux 3.7c and 3.6, GNU screen 5.0.2 and 4.09.01 and the terminal library of Alacritty 0.17.0 were
each sent both orders for four screens (a cursor saved in the primary buffer, one saved in the
alternate buffer, one saved inside a scroll region in origin mode, and a screen with no saved cursor
and a rendition in force), followed by `ESC 8` and a character, and the cursor was read back. After
the old order a terminal that reads the margins as a save put the cursor at the wrong place on three
screens, in every one of six runs of each. On the fourth, tmux and Alacritty, the two read back for
the rendition, gave the character the rendition in force when the sequence was written. After the
new order each put the cursor where the session had saved it, and tmux and Alacritty gave the
character the plain rendition, as they do on the same screen without margins. xterm 412 held the
same state after both orders in all 162 runs, which is what a terminal with the mode should do. The
sources are `vte/src/ansi.rs` 1737, `csi.c` 1263-1265, `input.c` 345 and 1804-1806 and `src/ansi.c`
959-961 for the four terminals that save, and `kitty/vt-parser.c` 1324-1336,
`termwiz/src/escape/csi.rs` 2059-2085, `term/src/terminalstate/mod.rs` 2313-2316,
`src/terminal/stream.zig` 1694-1705, `src/terminal/Terminal.zig` 1627-1631 and `charproc.c`
4884-4902 for the others.

Two terminals do not keep the other buffer as xterm does. GNU screen switches buffers only when its
`altscreen` setting is on, and the default is off. tmux throws away what is drawn in the alternate
screen when it leaves it. Neither matters to the stream, because every switch of buffer the
application makes tells the session to begin again, so the terminal is drawn again from the
canonical screen and no later byte reveals the buffer that is not showing. On a terminal that does
not switch, the rows of that buffer are drawn on the one screen it has and then drawn over, because
the restoration erases and redraws every line of the buffer that is showing.

## Fixtures

`fixtures/terminal/` holds nine files generated from the corpus in
`crates/kr-term/src/conformance.rs`, the manifest that lists every fixture, three files written by
hand (the client renderer's, the client encoder's and the console's legacy input) and the records of
physical terminals measured with `kr-term-probe`.

| File | What it pins | Requirements |
| --- | --- | --- |
| `classes.json` | One case per class-table row, and the unqualified forms of those rows | KR-REQ-08.15 to 08.39 |
| `byte-policy.json` | Raw C1, malformed UTF-8, nested passthrough, oversized strings and preludes, escape doubling | KR-ACC-024, KR-REQ-08.45 to 08.47 |
| `broker.json` | Every query and the exact reply bytes | KR-ACC-001, KR-REQ-08.05 |
| `width.json` | CJK, combining marks, emoji at both margins, emoji modifiers, regional indicators, keycap sequences, delayed wrap, bottom-row scrolling | KR-REQ-08.39 |
| `snapshot.json` | Snapshots mid-output and at alternate-screen transitions | KR-REQ-08.78, KR-REQ-08.81, KR-REQ-08.83 |
| `admission.json` | The geometries the budget admits and refuses, and the footprint each one reserves, the same on every supported host | KR-REQ-08.71, KR-REQ-08.79 |
| `profile.json` | What kr-vt/1 advertises, what it refuses, the identity bytes, and the library record | KR-REQ-08.10, KR-REQ-04.02, KR-REQ-04.24 |
| `terminfo-xterm-256color.json` | The pinned database and the class of every advertised capability | KR-REQ-08.11, KR-REQ-08.35 |
| `input-encodings.json` | The console's key records and the bytes the win32 input mode encodes each as, written by hand; `tests/win32_input.rs` checks the encoder against them | KR-REQ-08.52 |
| `console-legacy-input.json` | The legacy VT input the worker spells for the console's key records when the backend did not ask for records: the text, the control codes the console made, the arrows in both cursor modes, a surrogate pair, a character composed with Alt on the numeric keypad, and the keys that spell nothing; the records for Alt and 0233 in Windows Terminal and in a classic console window, and for a character outside the basic plane written to a console as text, were recorded from a Windows console, the others written by hand. A write is refused, whole, while `modifyOtherKeys` or the Kitty protocol is negotiated. `crates/kr-term/tests/console_keys.rs` checks the translation against the cases | KR-REQ-08.53 |
| `client-encodings.json` | The bytes the client's input encoder spells a key as under the ordinary encoding, `modifyOtherKeys` and the Kitty protocol, written by hand from xterm's documentation and the protocol's specification. `crates/kr-keys/tests/encoder_vectors.rs` checks the encoder against them; a vector made from the encoder's own output would compare it with itself | KR-REQ-08.59 |
| `projection.json` | What the client renders from a projection, written by hand | KR-REQ-08.40, KR-ACC-023 |
| `physical/*.json` | One physical terminal build's cursor answers to the probe corpus, beside the grid's | KR-REQ-08.03 |
| `capabilities.json` | The manifest: the six things the specification gives it, each with the fixtures that pin it and their digests | KR-REQ-08.11 |

Every case records the classes, the dispositions, the spans, the forwarded byte ranges, the replies,
the side effects and the diagnostics. Three assertions hold across the whole corpus: the grid
library never writes a byte, it never fails to recognise a sequence the engine approved, and no
consumed sequence contributes a forwarded byte.

### The capability manifest

The specification gives the signed capability manifest six things to own: sequence classes,
terminfo, worker responses, width, wrap and geometry, input encodings and renderer fixtures.
`crates/kr-term/src/capability.rs` lists them, each with the fixture files that pin it, and
`capabilities.json` names those files by digest. A fixture may be under more than one category: the
profile lists both the identity bytes the worker answers with and the input protocols it advertises.

`kr-term-fixtures --check`, the step that holds the committed fixtures to the engine in continuous
integration, fails when `capabilities.json` is not what the fixtures are now, so a change to any
fixture, one the engine does not generate included, moves the manifest in the same commit. It also
fails for a fixture file that no category owns. `--root <directory>` names the directory to write or
check in place of the workspace's. A release tree carries the manifest as
`share/terminal-capabilities.json`, beside the terminfo database (see
[the release manifest](../releases/manifest.md#the-terminals-capability-manifest-and-database)).

### Generated streams

The corpus is the streams someone thought of. `crates/kr-term/tests/generated/` holds a generator of
streams nobody did, and the invariants every one of them is held to (KR-ACC-024). A stream is a
seed: a seeded xorshift64\* picks up to 40 atoms from these:

- printable runs, valid scalars (CJK, joined emoji, combining marks, U+FFFD and encoded C1
  scalars), thirteen malformed forms, every raw C1 byte and every C0 byte;
- control sequences with private markers, up to six parameters joined by `;` and `:`, intermediates,
  embedded C0 bytes, parameters of 300 digits, and 7-bit and 8-bit introducers;
- OSC (with 52, 8 and 133 among the selectors), DCS, APC, PM and SOS strings ended by BEL, ST, CAN,
  SUB, a raw 0x9C, ESC and another byte, or nothing;
- tmux envelopes with doubled escapes nested to depth seven, where the bound is four (a small share of the envelopes reach past it);
- queries, side effects (OSC 52, 9, 99 and 777, and BEL) and graphics strings, each tagged by the
  generator with what it is, from its own tables and not from the class table.

Each stream is read whole, a byte at a time (under 128 KiB), in reads of 1 to 97 bytes and in reads
of 1 to 4,096 bytes, on an 80 by 24 grid or a 7 by 4 one. Separate tests build control strings of
each family just inside and just past their bounds (64 KiB, and 1 MiB for OSC 52), ended and not,
with queries in the tail, and a flood of 70,000 queries.

| Invariant | Safety claim |
| --- | --- |
| 1. The forwarded bytes lie only in events the lexer calls display or mode with the disposition forward | Yes |
| 2. The forwarded stream, lexed again, gives only forwardable events, and a new engine forwards all of it and asks and does nothing | Yes |
| 3. The forwarded bytes are valid UTF-8, hold no C1 scalar, hold no ENQ, BEL or `ESC Z` outside a string and none of the questions the class table's query rows list that a control sequence can ask (a device or status report, a mode report, `CSI > q`, `CSI ? u`, `CSI ? m`, a window report, and the parameter, checksum, colour and graphics reports), and a forwarded control string is an operating system command that neither acts (OSC 9, 52, 99, 777) nor asks (a bare `?` part of a palette, colour or key query; a title or link may carry one as text) and holds no control byte but its terminator, by a scan that reads neither the lexer nor the class table | Yes |
| 4. A tagged atom the lexer frames as one event is never forwarded, a query is answered where it stood, a side effect happens or is refused, and graphics produce nothing | Yes |
| 5. Where a read is cut changes nothing: the screen, the forwarded bytes, the side effects, the replies and the first projection | No |
| 6. The events cover the stream once, an event of the outer stream counted as it is and a tmux envelope's inner events counted once; only an empty envelope, which makes no event, leaves bytes unclaimed | No |
| 7. The engine is on ground after `close`, the grid library wrote nothing, the lane holds its bound, and a flood is reported, forwards no query and forwards its text | No |
| 8. Nothing in a control string past its bound acts, and exactly the queries outside the string are answered | Yes |

The checks for a safety claim are shown to fail: a test hands them a forwarded set the engine did
not produce, with a query, a clipboard write, a raw C1 control, an encoded C1 scalar or a control
string with a control byte in it, and each is named. `KR_FUZZ_STREAMS` sets how many seeds a run
takes (1,000 by default, from zero). A failing stream is its seed, and the failure prints its bytes.

The generator found two defects, both fixed. A text run read after a raw C1 byte carried the byte's
flag when a read ended before the next scalar, so whether the text was forwarded depended on where
reads ended, and a flood of queries that followed an 8-bit one lost its text; the flag now belongs to
the sequence that was pending and is cleared when it is read. Reading a cell through the grid
library's accessor by position converted a line held in its compact form into one cell per column,
and the two forms keep a blank past the end of the text differently, so the screen differed with the
read; the cell is now read from the line as it is. A blank printed past the end of a compact line is
implicit there, and a combining mark that follows it joins the blank all the same. The other
invariants held for every stream.

What the generator reaches: bytes into one engine on an 80 by 24 or a 7 by 4 grid, at one reading of
the clock, with no resize, no change of lease and no second client. That covers the lexer, the
policy, the grid adapter, the broker and the lane. It does not reach the worker's pseudo-terminal,
the timing of a writer, a physical terminal, or the hyperlink and resident-state bounds: a link is
admitted by reading the state once for each read, so near a bound a refusal can change with the read.
A stream of 40 atoms is short, and the flood and the oversized strings are the long ones. Randomness
stops at the seeds a run takes.

The class table approves some sequences that the grid library does not implement: character-set
designations with finals the library lacks (`ESC ( j`, `ESC ( w`) and control sequences with extra
parameters (`CSI 99;0; A`). The engine consumes them as unclassified sequences and none is
forwarded, so no invariant breaks, and the corpus fixtures' check that nothing is unrecognised holds
for the corpus only. In the first 1,000 streams 90 events are such sequences; the test prints the
count.

## Building and checking

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p kr-term
cargo run -p kr-term --bin kr-term-fixtures -- --check
```

After changing behaviour, regenerate the fixtures and commit them with the change:

```bash
cargo run -p kr-term --bin kr-term-fixtures
```

Regeneration gives the same bytes on every supported host, because every figure the admission
fixture records is fixed rather than read from the machine. So the check above is a check on the
code, not on where it ran.

The KR-PERF-007 figure comes from an optimised build, one test at a time, because three of the
tests in that file are timings and they measure each other otherwise:

```bash
cargo test -p kr-term --release --test perf -- --nocapture --test-threads=1
```

Each rate is what three passes sustained together, every byte they drained over every second they
took, after a warm-up pass that is discarded. Each run records the operating system, the
architecture, the processors and the processor's own name, and prints every pass beside the total.
A rate is a property of the engine, and the first pass through a fresh process is not: it pays for
the allocator growing its arena and for the first touch of every page the grid and the row cache
come to hold. The fastest pass observed is printed as well and decides nothing; nothing in the run
establishes that anything interfered with the others. What the target is asserted against is the
figure the passes sustained together, because that is what a rate target is about: three passes at
3, 3 and 6 MiB/s sustained 3.6 MiB/s and fail.

Every bound is checked before the rate and on every pass, the warm-up included: the response
lane's queue, the session budget and the historical row cache, each at the largest reading any pass
reached rather than the reading it ended on. A bound that was passed halfway through and given back
is a bound that was passed, and a host too slow for the rate still reports whether anything grew
without one. Those readings are the engine's own accounting sampled between reads, so they say
nothing about what a single read held while it was inside one, and nothing about what an allocator
was holding around it.

Each run writes its host, its figures and its verdict to the directory `KR_TEST_ARTIFACTS_DIR`
names, or to a directory of its own under the temporary folder where it is unset, before it asserts
anything, so a run that fell short keeps the number it measured and the processor
it measured it on rather than only the failure. A run that cannot write it fails rather than
carrying on with nothing kept. The command above sets nothing, so a local run prints its record and
keeps no file; continuous integration sets it and retains the directory.

### What a read costs

A read is one lexical pass over its bytes, a policy decision for each event that pass produced, the
grid work each event asks for, and a measurement of resident state. The cells a read reads are the
cells of the bytes it carries and the cells of a screen, whatever the history behind that screen and
however long the session has been printing. Two things about a measurement still grow with the rows
a session holds. It steps over every retained row to find the rows that are showing, reading none of
them, because the library offers no borrow of one row of a screen that is right for both halves of
the deque its rows sit in. And what the hyperlink objects cost has to be found wherever the objects
sit, which does read every row of both buffers; that one is taken on its own schedule rather than on
every read:

* the lexical pass appends a run of printable bytes in one step rather than a byte at a time, and
  reuses the buffer it collects a sequence in rather than handing it over, so a sequence no longer
  than the room that buffer has already grown to costs no allocation to collect. A sequence longer
  than that still grows the buffer, once for each time the room it has runs out, and a sequence
  longer than the inline form still allocates the copy the event carries;
* a run of text is drawn from the event's own bytes rather than from a copy of it, because the
  profile's width model cuts the run where the library's cluster reducer would not and the copy an
  adaptation would build is never read;
* the actions any other event adapts to are handed to the grid library rather than copied to it on
  the session's own path, and a parameter list is split into the shape the class table is written in
  without growing as it goes. `CanonicalGrid::apply` still returns the actions it applied, for a
  caller that wants them;
* what the screens hold is read from the rows that are showing, what their records cost from how
  many rows there are, and what the retained rows hold is carried. The walk that finds the rows that
  are showing steps over the retained ones for an index comparison each and reads no cell of one;
* what the hyperlink objects cost is the one figure that has to be found wherever the objects sit,
  because an object is shared and a row that is not showing can be the only place one sits. That is
  read every sixty-fourth read, before a link is charged that the reserved figure says would not
  fit, and when something asked.

### What the target measures on real hosts

The figures below are what this engine measured on the hosts it has run on, in September 2026, each
one the rate three passes sustained after a discarded warm-up. Neither stream is reliably the harder
of the two: the one that scrolls pays for every row joining the historical cache, and the plain one
spends most of what it is asked to do on clearing the screen, which writes the cells of every row
the erasure covers that is not already empty.

| Host | Plain stream | Stream that scrolls | Measured on |
| --- | --- | --- | --- |
| Apple M4 Pro, 12 processors | 11.9 to 12.4 MiB/s | 10.6 to 11.5 MiB/s | local runs |
| AMD EPYC 7763 64-Core, 4 processors | 6.1 to 6.2 MiB/s | 5.9 MiB/s | hosted CI runs |
| AMD EPYC 9V74 80-Core, 4 processors | 5.9 to 7.5 MiB/s | 6.1 to 7.7 MiB/s | hosted CI runs |
| Intel Xeon Platinum 8573C, 4 processors | 8.0 to 8.1 MiB/s | 7.4 to 7.6 MiB/s | hosted CI runs |
| Intel Xeon Platinum 8370C, 4 processors | 7.0 MiB/s | 6.4 MiB/s | hosted CI runs |
| Intel Xeon 6973P-C, 4 processors | 9.7 MiB/s | 9.3 MiB/s | hosted CI runs |

Each row represents one host's sampled runs, and so should not be considered a fixed property of that processor. The platform name denotes a class of processor rather than a machine. Even using the same class of processor, there can be a 25% difference between plain streams, so the rows above are not a ranking of processors. Each run retains the figures, the processor and the verdict it measured. Two of the EPYC 9V74 runs are 27% apart on the plain stream and 26% apart on the one that scrolls.

Section 27 asks a reference host for at least four CPU cores and 8 GiB, so four processors is the
floor a host has to meet the target on, and every four-processor host above meets it on both
streams. A faster host clearing the target does not settle a slower one: the figure is asserted on
every optimised run, so a host that does not reach it says so, and the run keeps the number and the
processor.

It drains a 5 MiB stream of mixed text, colour changes, cursor movement, wide characters,
hyperlinks, alternate-screen churn and queries, and checks that the response lane, the row cache and
the session budget all stayed inside their bounds while it did.

It drains a second 5 MiB stream that scrolls. The first one clears its screen as often as it prints,
so rows rarely leave it and the historical cache stays empty; an application printing into a session
scrolls, every row it prints joins the cache, and the cache is enforced on the way. That is the load
a host actually carries, and it has to hold the target too. Beside it is a benchmark that feeds the
same bytes to two sessions, one whose history is emptied before every read and one whose history is
at its bound and evicting on every row, and asserts that the two reads cost about the same.
