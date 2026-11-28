//! What a person said, read by the host.
//!
//! Section 15 ¶1 and ¶7: the host coordinator interprets delegations. The paired device hands the
//! host the transcript fragments it vouches for ([`TranscriptFragment`]), and this module turns
//! them into the one thing the coordinator then checks: an [`Interpretation`] of what was asked for.
//! No model is called and nothing is guessed. The grammar is closed and says so: the **whole**
//! utterance has to be one of the requests below, and anything else is [`Misread`], with a
//! sentence that tells the person what the host does read.
//!
//! | Said | Becomes |
//! | --- | --- |
//! | "status", "what is the status of session 3" | read the status of the session |
//! | "brief me on session three" | read a briefing on the session |
//! | "go to session 3", "open session twenty one" | go to the session |
//! | "close session 3" | close the session, once the device confirms it on its unlocked screen |
//! | "tell session 3 to fix the build", "write a prompt for session 3 saying fix the build" | compose a prompt for the session; the rest of what was said is its text |
//! | "send it to session 3", "yes, submit the prompt to session three" | submit the composed prompt, naming the session it goes to |
//!
//! A session is named by its display number, written as the provider's transcript writes it: in
//! digits (any number a 64-bit number holds), or in words from zero to ninety-nine ("twenty three"
//! and "twenty-three" alike). A request that names no session means the call's one session, when
//! the call reaches only one; a close and a submission always name their session. A question is the
//! same request, except for a close and a submission, which are statements: "close session 3?" and
//! "could you send it to session 3" are not read. Negation, a second request, a word the grammar
//! does not hold, and a number that cannot be read are each refused, because a host that acted on a
//! guess about what a person meant would be acting on content, and section 19 says content is never
//! authority.
//!
//! **A composed prompt's text is data.** What follows "tell session 3 to" is the person's words,
//! kept as they were said except that the stops and quotation marks that surround the whole of it
//! are taken off: "tell session 3 to close session 3" composes a prompt that says so and closes
//! nothing. The text is read once, here, and nothing in it is read again as a request.

use std::fmt;

use kr_protocol::ids::{AgentTurnId, ApprovalRequestId};
use kr_protocol::scalars::Digest256;
use kr_protocol::voice::{TranscriptFragment, VoiceAction};

/// The session a person named in a clear spoken confirmation, for an action that needs one.
///
/// Section 15 ¶13 requires the confirmation to name the destination, so the host checks the name
/// against the session it is about to submit to rather than accepting that one was given. Whether
/// the words were a clear confirmation is the interpreter's to decide, and it gives a destination
/// only for an utterance that is one. A grammar cannot know which session a number is, so it gives
/// the number the speaker said and the coordinator resolves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpokenDestination {
    /// The display number of the session the speaker named.
    pub number: u64,
}

/// The text of a prompt a person spoke, as they said it.
///
/// Data, never authority, and never quoted: its `Debug` prints nothing of it, so a log line or a
/// panic message that formats a request, a proposal or a draft cannot carry what a person said.
#[derive(Clone, PartialEq, Eq)]
pub struct PromptBody(String);

impl PromptBody {
    /// Wraps spoken text, or nothing for text with no word in it.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Option<Self> {
        let text = text.into();
        (!text.trim().is_empty()).then_some(Self(text))
    }

    /// The text as it was said.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PromptBody {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PromptBody(..)")
    }
}

/// An approval answer, with the details of the request it answers.
///
/// Section 15 ¶13: an approval decision requires the verified request's details and an explicit
/// answer. The host compares the details against the approval it holds, so a model that invented
/// them is refused rather than believed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedApprovalAnswer {
    /// The approval being answered.
    pub approval_request_id: ApprovalRequestId,
    /// The digest of the request's details as the host read them out.
    pub details_digest: Digest256,
    /// The explicit answer. Nothing is inferred from a transcript.
    pub approved: bool,
}

/// What a person asked for, as the host read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interpretation {
    /// What to do.
    pub action: VoiceAction,
    /// The display number of the session the words name, when they name one.
    pub session_number: Option<u64>,
    /// The session a clear spoken confirmation named, for an action that needs one. An
    /// interpreter sets it only for words that are such a confirmation.
    pub spoken_destination: Option<SpokenDestination>,
    /// The approval answer, for an action that answers one.
    pub approval: Option<VerifiedApprovalAnswer>,
    /// The turn to cancel, for an action that cancels one.
    pub turn_id: Option<AgentTurnId>,
    /// The text of the prompt, for an action that composes one.
    pub body: Option<PromptBody>,
}

impl Interpretation {
    /// A request for `action` on the session numbered `session_number`, naming nothing else.
    #[must_use]
    pub const fn of(action: VoiceAction, session_number: Option<u64>) -> Self {
        Self {
            action,
            session_number,
            spoken_destination: None,
            approval: None,
            turn_id: None,
            body: None,
        }
    }
}

/// Why the words were not read as a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Misread {
    /// The words are not one of the requests this host reads, said whole.
    NotARequest,
    /// The words ask about a session by a number that cannot be read.
    UnreadableNumber,
    /// The words confirm sending a prompt and name no session.
    NoDestination,
}

impl Misread {
    /// What a person is told. It never quotes what they said.
    #[must_use]
    pub const fn detail(self) -> &'static str {
        match self {
            Self::NotARequest => {
                "this host reads a request for the status of a session, a briefing on one, to \
                 go to one, to close one, to compose a prompt for one, or to send the prompt \
                 that was composed, said on its own. A close and a send are statements, not \
                 questions. Say it again as one of those."
            }
            Self::UnreadableNumber => {
                "the session number could not be read. Say the number of the session, for \
                 example session 3."
            }
            Self::NoDestination => {
                "a confirmation to send a prompt names the session it goes to. Say it again \
                 with the session, for example send it to session 3."
            }
        }
    }
}

impl fmt::Display for Misread {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.detail())
    }
}

/// Reads what was said into what was asked for.
///
/// A seam so that the coordinator's own tests can script requests the product grammar does not
/// hold; the host builds the coordinator with [`GrammarInterpreter`] and nothing else.
///
/// **The interpreter reads the confirmation.** The coordinator checks which session a destination
/// names and nothing about the words behind it, so an interpreter gives
/// [`Interpretation::spoken_destination`] only for an utterance that is a clear confirmation, and
/// gives none for anything else.
pub trait DelegationInterpreter: Send + Sync + fmt::Debug {
    /// Reads the fragments of one delegation, in the order they were said.
    ///
    /// # Errors
    ///
    /// Returns why the words are not a request.
    fn interpret(&self, fragments: &[TranscriptFragment]) -> Result<Interpretation, Misread>;
}

/// The grammar of the table at the top of this module.
#[derive(Clone, Copy, Debug, Default)]
pub struct GrammarInterpreter;

/// Ways to begin a request for `action`, as words. Matching tries every one.
const LEADS: &[(VoiceAction, &[&str])] = &[
    (VoiceAction::Status, &["status"]),
    (VoiceAction::Status, &["what", "is", "the", "status"]),
    (VoiceAction::Status, &["what's", "the", "status"]),
    (VoiceAction::Status, &["whats", "the", "status"]),
    (VoiceAction::Status, &["give", "me", "the", "status"]),
    (VoiceAction::Status, &["show", "me", "the", "status"]),
    (VoiceAction::Status, &["tell", "me", "the", "status"]),
    (VoiceAction::Brief, &["brief"]),
    (VoiceAction::Brief, &["briefing"]),
    (VoiceAction::Brief, &["brief", "me"]),
    (VoiceAction::Brief, &["give", "me", "a", "briefing"]),
    (VoiceAction::Brief, &["give", "me", "a", "brief"]),
    (VoiceAction::Brief, &["give", "me", "the", "briefing"]),
    (VoiceAction::Navigate, &["go", "to"]),
    (VoiceAction::Navigate, &["switch", "to"]),
    (VoiceAction::Navigate, &["navigate", "to"]),
    (VoiceAction::Navigate, &["take", "me", "to"]),
    (VoiceAction::Navigate, &["show", "me"]),
    (VoiceAction::Navigate, &["open"]),
    (VoiceAction::CloseSession, &["close"]),
];

/// Words that join a status or a briefing to the session it is about.
const CONNECTORS: &[&str] = &["of", "on", "for", "about"];

impl DelegationInterpreter for GrammarInterpreter {
    fn interpret(&self, fragments: &[TranscriptFragment]) -> Result<Interpretation, Misread> {
        let spoken = utterance(fragments);
        let said = words_of(&spoken);
        let all: Vec<&str> = said.words.iter().map(String::as_str).collect();
        let (words, asked) = without_politeness(&all);
        // A close, a composition and a send are statements. A mark of a stop is a boundary between
        // words and costs a request nothing, so a question is found in the text itself as well as
        // in the words.
        let questioned = asked || spoken.chars().any(|each| QUESTION_MARKS.contains(&each));

        if !questioned {
            if let Some(read) = composition(&spoken, &said, &all)? {
                return Ok(read);
            }
            if let Some(number) = confirmation(words)? {
                return Ok(Interpretation {
                    spoken_destination: Some(SpokenDestination { number }),
                    ..Interpretation::of(VoiceAction::SubmitPrompt, Some(number))
                });
            }
        }

        let mut worst = Misread::NotARequest;
        for (action, lead) in LEADS {
            if *action == VoiceAction::CloseSession && questioned {
                continue;
            }
            let Some(rest) = words.strip_prefix(*lead) else {
                continue;
            };
            match request(*action, rest) {
                Ok(session_number) => return Ok(Interpretation::of(*action, session_number)),
                Err(Misread::UnreadableNumber) => worst = Misread::UnreadableNumber,
                Err(Misread::NotARequest | Misread::NoDestination) => {}
            }
        }
        Err(worst)
    }
}

/// The marks that ask a question, in the scripts a transcript is written in.
const QUESTION_MARKS: &[char] = &[
    '?', '\u{037e}', '\u{055e}', '\u{061f}', '\u{2047}', '\u{2048}', '\u{2049}', '\u{fe16}',
    '\u{fe56}', '\u{ff1f}',
];

/// The fragments as one text, in the order they were said. A fragment that ends in the hyphen of
/// a word ("twenty-") runs on into the next with no space, so that a number the provider cut at its
/// hyphen is one word again. What follows the hyphen is not checked here: "twenty-" and "please"
/// make "twenty-please", which is no number word and is refused where numbers are read.
fn utterance(fragments: &[TranscriptFragment]) -> String {
    let mut spoken = String::new();
    for fragment in fragments {
        if !spoken.is_empty() && !ends_in_a_joining_hyphen(&spoken) {
            spoken.push(' ');
        }
        spoken.push_str(fragment.text.as_str());
    }
    spoken
}

/// Whether `text` ends in a hyphen that follows a letter.
fn ends_in_a_joining_hyphen(text: &str) -> bool {
    let mut backwards = text.chars().rev();
    matches!(backwards.next(), Some('-' | '\u{2010}' | '\u{2011}'))
        && backwards.next().is_some_and(char::is_alphabetic)
}

/// What stands between two words where a mark was set aside. It holds a space, which no word
/// split at whitespace can hold, so nothing a person says is ever equal to it.
const BOUNDARY: &str = " ";

/// Marks a token may begin with: an opening quotation mark or bracket.
const OPENING: &[char] = &['"', '(', '\''];

/// Marks a token may end with, before and after its stop: a closing quotation mark or bracket.
///
/// The plain single and double quotation marks are closers although a typewriter writes a foot, an
/// inch, a minute or a second with them: refusing them would refuse every request in single
/// quotation marks that ends in a digit. The prime and the acute accent are never closers; they
/// stay in their token and make a number no number.
const CLOSING: &[char] = &[')', '"', '\''];

/// The stops of a sentence. One of them ends a token; several together ("..", "?!") do not, and
/// the token is then no word the grammar holds.
const STOPS: &[char] = &['.', ',', '!', '?', ';', ':'];

/// The words of `spoken`, lower-cased, and a [`BOUNDARY`] wherever a mark was set aside.
///
/// The rule that decides what a word is: **a mark never disappears from between two words.** A
/// mark at the front of a token (an opening quotation mark or bracket) or at its back (a closing
/// one, and one stop) is set aside, and puts a boundary there, so that what stood on either side of
/// it is not read as one thing ("twenty, three" is two words and a boundary, never twenty-three).
/// A boundary at the start or the end of the whole utterance is dropped before the words are read
/// ([`bare`]), so a stop that ends what was said, or a quotation round all of it, costs nothing.
/// **Nothing inside a token is ever removed, and nothing is changed but its case and the variant
/// forms of a mark ([`plain_marks`])**: "-3", ".3", "3.5", "1,000", "3'4" and "3,please" are each
/// one token that is no number, and "what's" is a word of its own, which the leads hold as it is
/// written and as it is written without its apostrophe. A hyphen never stands for a space; the one
/// hyphenated word the grammar holds is a ten and a unit ("twenty-three"), which [`number_of`]
/// reads as the word it is. A mark at the end of what was said is set aside only if it ends a
/// sentence or closes a quotation or a bracket; any other mark stays in the last word and makes
/// it no number.
fn words_of(spoken: &str) -> Said {
    let mut said = Said::default();
    for (token, raw) in plain_marks(spoken).split_whitespace().enumerate() {
        let opened = raw.trim_start_matches(OPENING);
        if opened.len() != raw.len() {
            said.set_aside(token);
        }
        let closed = opened.trim_end_matches(CLOSING);
        let stopped = closed.strip_suffix(STOPS).unwrap_or(closed);
        let core = stopped.trim_end_matches(CLOSING);
        if !core.is_empty() {
            said.words.push(core.to_lowercase());
            said.tokens.push(token);
        }
        if core.len() != opened.len() {
            said.set_aside(token);
        }
    }
    said
}

/// The words of an utterance, and which whitespace-separated piece of the text each came from.
#[derive(Default)]
struct Said {
    /// The words, lower-cased, and a [`BOUNDARY`] wherever a mark was set aside.
    words: Vec<String>,
    /// The piece of the text each entry of `words` came from, counted from the first piece.
    tokens: Vec<usize>,
}

impl Said {
    fn set_aside(&mut self, token: usize) {
        if self.words.last().is_some_and(|last| last != BOUNDARY) {
            self.words.push(BOUNDARY.to_owned());
            self.tokens.push(token);
        }
    }
}

/// Where each whitespace-separated piece of `spoken` begins, in bytes.
fn token_starts(spoken: &str) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut inside = false;
    for (at, each) in spoken.char_indices() {
        let space = each.is_whitespace();
        if !space && !inside {
            starts.push(at);
        }
        inside = !space;
    }
    starts
}

/// `spoken` with the variants of a quotation mark, an apostrophe and a hyphen that a transcript
/// writes put as the plain mark, so that one rule reads them all. A mark becomes a mark, never a
/// letter, a digit or a space. The apostrophes are the ones a transcript writes: the single
/// quotation marks, the modifier letter and the grave accent. The prime and the acute accent are
/// no apostrophe here; beside a number they say something else, so they stay in their token.
fn plain_marks(spoken: &str) -> String {
    spoken
        .chars()
        .map(|each| match each {
            '\u{2018}' | '\u{2019}' | '\u{02bc}' | '`' => '\'',
            '\u{201c}' | '\u{201d}' | '\u{201e}' => '"',
            '\u{2010}' | '\u{2011}' => '-',
            other => other,
        })
        .collect()
}

/// `words` without a boundary at its start or its end.
fn bare<'a, 'b>(words: &'a [&'b str]) -> &'a [&'b str] {
    let mut words = words;
    while let [BOUNDARY, rest @ ..] = words {
        words = rest;
    }
    while let [rest @ .., BOUNDARY] = words {
        words = rest;
    }
    words
}

/// `words` without the courtesies a person puts round a request, and whether one of them asked
/// for it as a question ("can you", "could you", "would you").
fn without_politeness<'a, 'b>(words: &'a [&'b str]) -> (&'a [&'b str], bool) {
    let mut words = bare(words);
    let mut asked = false;
    if let [rest @ .., "please"] = words {
        words = bare(rest);
    }
    loop {
        let before = words.len();
        for (lead, question) in [
            (&["please"][..], false),
            (&["can", "you"], true),
            (&["could", "you"], true),
            (&["would", "you"], true),
        ] {
            if let Some(rest) = words.strip_prefix(lead) {
                words = bare(rest);
                asked |= question;
            }
        }
        if words.len() == before {
            return (words, asked);
        }
    }
}

/// The rest of a request for `action` after its lead: an optional connector, and the session.
///
/// Returns the session's number, or nothing for a request that names none.
fn request(action: VoiceAction, rest: &[&str]) -> Result<Option<u64>, Misread> {
    let rest = if matches!(action, VoiceAction::Navigate | VoiceAction::CloseSession) {
        rest
    } else if let [first, tail @ ..] = rest {
        if CONNECTORS.contains(first) {
            tail
        } else {
            rest
        }
    } else {
        rest
    };
    if rest.is_empty() {
        // Going somewhere needs somewhere to go, and closing needs something to close; a status or
        // a briefing may mean the call's one session, which the coordinator decides.
        return if matches!(action, VoiceAction::Navigate | VoiceAction::CloseSession) {
            Err(Misread::NotARequest)
        } else {
            Ok(None)
        };
    }
    let rest = rest.strip_prefix(&["the"]).unwrap_or(rest);
    let Some(number) = rest.strip_prefix(&["session"]) else {
        return Err(Misread::NotARequest);
    };
    match number_of(number) {
        Some((value, used)) if used == number.len() => Ok(Some(value)),
        // A number, and then more: a second request, or words the grammar does not hold.
        Some(_) => Err(Misread::NotARequest),
        None => Err(Misread::UnreadableNumber),
    }
}

/// Words that join the session of a composition to the text of its prompt.
const PROMPT_JOINERS: &[&[&str]] = &[&["saying"], &["that", "says"], &["to", "say"]];

/// Ways to begin a composition, and the words that end its opening and begin the prompt.
///
/// Each names its session and puts a joining word between the number and the text, so that the
/// text never runs on from the number ("session twenty one fix it" is not session 21 and "fix it").
const COMPOSE_LEADS: &[(&[&str], &[&[&str]])] = &[
    (&["tell", "session"], &[&["to"]]),
    (&["ask", "session"], &[&["to"]]),
    (&["write", "a", "prompt", "for", "session"], PROMPT_JOINERS),
    (
        &["compose", "a", "prompt", "for", "session"],
        PROMPT_JOINERS,
    ),
];

/// Reads a composition: a lead that names a session, a joining word, and then the prompt.
///
/// The prompt is the rest of what was said, as it was said: the text from its first word to the end
/// of the utterance, with only the stops and quotation marks that surround all of it taken off, so
/// a stop or a "please" inside or at its end stays. Nothing in it is read as a request. Returns
/// nothing for words that begin no composition.
fn composition(
    spoken: &str,
    said: &Said,
    words: &[&str],
) -> Result<Option<Interpretation>, Misread> {
    let mut at = 0;
    while words.get(at) == Some(&BOUNDARY) {
        at += 1;
    }
    if words.get(at) == Some(&"please") {
        at += 1;
        while words.get(at) == Some(&BOUNDARY) {
            at += 1;
        }
    }
    let rest = &words[at.min(words.len())..];
    for (lead, joiners) in COMPOSE_LEADS {
        let Some(after) = rest.strip_prefix(*lead) else {
            continue;
        };
        let Some((number, used)) = number_of(after) else {
            return Err(Misread::UnreadableNumber);
        };
        let after = &after[used..];
        let Some(joiner) = joiners.iter().find(|joiner| after.starts_with(joiner)) else {
            return Err(Misread::NotARequest);
        };
        let from = words.len() - after.len() + joiner.len();
        let mut first = from;
        while words.get(first) == Some(&BOUNDARY) {
            first += 1;
        }
        let Some(token) = said.tokens.get(first) else {
            return Err(Misread::NotARequest);
        };
        let Some(start) = token_starts(spoken).get(*token).copied() else {
            return Err(Misread::NotARequest);
        };
        let Some(body) = PromptBody::new(outside_marks_off(&spoken[start..])) else {
            return Err(Misread::NotARequest);
        };
        return Ok(Some(Interpretation {
            body: Some(body),
            ..Interpretation::of(VoiceAction::ComposePrompt, Some(number))
        }));
    }
    Ok(None)
}

/// Quotation marks and brackets that surround a whole text, as the opening and the closing mark.
const SURROUNDS: &[(char, char)] = &[
    ('"', '"'),
    ('\u{201c}', '\u{201d}'),
    ('\u{2018}', '\u{2019}'),
    ('(', ')'),
];

/// `text` without the stops that end it and the quotation marks or brackets that surround all of
/// it, and nothing else changed. A mark inside the text, or one that has no partner, stays.
fn outside_marks_off(text: &str) -> &str {
    let mut text = text;
    loop {
        let trimmed =
            text.trim_end_matches(|each: char| each.is_whitespace() || STOPS.contains(&each));
        let trimmed = trimmed.trim_start();
        let mut chars = trimmed.chars();
        // A pair surrounds the whole text only when neither of its marks stands inside it: "(a) and
        // (b)" is two parts and no surround.
        let unwrapped = match (chars.next(), chars.next_back()) {
            (Some(first), Some(last))
                if SURROUNDS.contains(&(first, last))
                    && !chars.as_str().contains(first)
                    && !chars.as_str().contains(last) =>
            {
                chars.as_str()
            }
            _ => trimmed,
        };
        if unwrapped.len() == text.len() {
            return unwrapped;
        }
        text = unwrapped;
    }
}

/// The openers of a confirmation, which say yes and nothing else.
const AFFIRMATIONS: &[&str] = &["yes", "yeah", "okay", "ok"];

/// What a confirmation sends: the prompt that was composed, said in one of these ways.
const SENT: &[&[&str]] = &[&["it"], &["that"], &["the", "prompt"], &["the", "draft"]];

/// Reads a confirmation to send the composed prompt and the session it names.
///
/// The whole utterance has to be one: an optional "yes", "send" or "submit", what is sent, and
/// "to session" with a number. A confirmation that names no session ("yes", "send it", "send it to
/// this session") is refused with a sentence that asks for one, and anything else that is said
/// beside it is no confirmation. Returns nothing for words that begin none.
fn confirmation(words: &[&str]) -> Result<Option<u64>, Misread> {
    let affirmed = AFFIRMATIONS.iter().find(|each| words.first() == Some(each));
    let mut rest = words;
    if affirmed.is_some() {
        rest = bare(&rest[1..]);
        if rest.is_empty() {
            return Err(Misread::NoDestination);
        }
    }
    let Some(sent) = rest
        .strip_prefix(&["send"])
        .or_else(|| rest.strip_prefix(&["submit"]))
    else {
        return if affirmed.is_some() {
            Err(Misread::NotARequest)
        } else {
            Ok(None)
        };
    };
    let Some(sent) = SENT.iter().find_map(|what| sent.strip_prefix(*what)) else {
        return Err(Misread::NotARequest);
    };
    let Some(to) = sent.strip_prefix(&["to"]) else {
        return if sent.is_empty() {
            Err(Misread::NoDestination)
        } else {
            Err(Misread::NotARequest)
        };
    };
    let to = to.strip_prefix(&["the"]).unwrap_or(to);
    let Some(number) = to.strip_prefix(&["session"]) else {
        // "to that one", "to this session": a way to point at a session, and no name for it.
        return if matches!(to, ["this" | "that", "session" | "one"]) {
            Err(Misread::NoDestination)
        } else {
            Err(Misread::NotARequest)
        };
    };
    match number_of(number) {
        Some((value, used)) if used == number.len() => Ok(Some(value)),
        Some(_) => Err(Misread::NotARequest),
        None if number.is_empty() => Err(Misread::NoDestination),
        None => Err(Misread::UnreadableNumber),
    }
}

/// Whether `text`, said whole, reads as a confirmation to send the composed prompt: with a session
/// named or without one.
///
/// A prompt that reads so is refused where it is composed, because the model reads it aloud and
/// a person who answers with the same words would have spoken a confirmation of a prompt they only
/// heard. Whether the words were asked as a question does not matter here, nor a trailing "please".
pub(crate) fn reads_as_confirmation(text: &str) -> bool {
    let said = words_of(text);
    let all: Vec<&str> = said.words.iter().map(String::as_str).collect();
    let (words, _) = without_politeness(&all);
    matches!(
        confirmation(words),
        Ok(Some(_)) | Err(Misread::NoDestination)
    )
}

/// The number the words begin with, and how many words it took, when they begin with one.
fn number_of(words: &[&str]) -> Option<(u64, usize)> {
    let first = *words.first()?;
    if first.bytes().all(|byte| byte.is_ascii_digit()) {
        return first.parse::<u64>().ok().map(|value| (value, 1));
    }
    if let Some(value) = small(first) {
        return Some((value, 1));
    }
    // "twenty-three": a ten and a unit, written as one word. A hyphen that joins anything else, or
    // joins nothing, makes no number.
    if let Some((ten, unit)) = first.split_once('-') {
        let unit = small(unit).filter(|unit| (1..10).contains(unit))?;
        return Some((tens(ten)? + unit, 1));
    }
    let tens = tens(first)?;
    // "twenty three": a ten and then a unit.
    match words.get(1).and_then(|next| small(next)) {
        Some(unit) if (1..10).contains(&unit) => Some((tens + unit, 2)),
        _ => Some((tens, 1)),
    }
}

/// Zero to nineteen, in words.
fn small(word: &str) -> Option<u64> {
    Some(match word {
        "zero" => 0,
        "one" => 1,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        "thirteen" => 13,
        "fourteen" => 14,
        "fifteen" => 15,
        "sixteen" => 16,
        "seventeen" => 17,
        "eighteen" => 18,
        "nineteen" => 19,
        _ => return None,
    })
}

/// Twenty to ninety, in words.
fn tens(word: &str) -> Option<u64> {
    Some(match word {
        "twenty" => 20,
        "thirty" => 30,
        "forty" => 40,
        "fifty" => 50,
        "sixty" => 60,
        "seventy" => 70,
        "eighty" => 80,
        "ninety" => 90,
        _ => return None,
    })
}
