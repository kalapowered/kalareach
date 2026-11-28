//! What the host's grammar reads of what a person said, as a table of utterances.
//!
//! The grammar is closed, so the table is the specification: each line is something a person says,
//! written as a provider's transcript writes it, and what the host reads of it. A request is one of
//! the four the grammar holds; anything else is not a request, and a number that cannot be read
//! is its own answer.

use kr_protocol::scalars::U64;
use kr_protocol::voice::{FragmentText, TranscriptFragment, VoiceAction};
use kr_voice::{DelegationInterpreter, GrammarInterpreter, Interpretation, Misread};

fn fragments(texts: &[&str]) -> Vec<TranscriptFragment> {
    texts
        .iter()
        .enumerate()
        .map(|(index, text)| TranscriptFragment {
            start_ms: U64::new(u64::try_from(index).expect("a small index") * 100),
            end_ms: U64::new(u64::try_from(index).expect("a small index") * 100 + 90),
            text: FragmentText::new(*text).expect("a fragment"),
        })
        .collect()
}

/// What the host read: the action and the number of the session it names, when it names one.
type Read = (VoiceAction, Option<u64>);

fn read(texts: &[&str]) -> Result<Read, Misread> {
    GrammarInterpreter.interpret(&fragments(texts)).map(|read| {
        assert!(read.spoken_destination.is_none() && read.approval.is_none());
        assert!(read.turn_id.is_none() && read.body.is_none());
        (read.action, read.session_number)
    })
}

fn interpreted(texts: &[&str]) -> Result<Interpretation, Misread> {
    GrammarInterpreter.interpret(&fragments(texts))
}

/// A composition as the host read it: the session number and the text, as said.
fn composed(texts: &[&str]) -> Result<(u64, String), Misread> {
    let read = interpreted(texts)?;
    assert_eq!(read.action, VoiceAction::ComposePrompt, "{texts:?}");
    assert!(read.spoken_destination.is_none() && read.approval.is_none());
    assert!(read.turn_id.is_none());
    Ok((
        read.session_number
            .expect("a composition names its session"),
        read.body
            .expect("a composition has its text")
            .as_str()
            .to_owned(),
    ))
}

/// A confirmation as the host read it: the number of the session it names.
fn confirmed(texts: &[&str]) -> Result<u64, Misread> {
    let read = interpreted(texts)?;
    assert_eq!(read.action, VoiceAction::SubmitPrompt, "{texts:?}");
    assert!(read.approval.is_none() && read.turn_id.is_none() && read.body.is_none());
    let named = read
        .spoken_destination
        .expect("a confirmation names a session");
    assert_eq!(read.session_number, Some(named.number), "{texts:?}");
    Ok(named.number)
}

/// KR-REQ-15.11: the requests the grammar holds, in the forms a transcript writes them, and the
/// words it refuses.
#[test]
fn the_grammar_reads_the_requests_it_holds_and_nothing_else() {
    use VoiceAction::{Brief, CloseSession, Navigate, Status};

    let reads: &[(&[&str], Read)] = &[
        // Status, in each lead the grammar holds, with the session named in digits and in words.
        (&["status"], (Status, None)),
        (&["Status."], (Status, None)),
        (&["status session 3"], (Status, Some(3))),
        (&["Status of session three."], (Status, Some(3))),
        (&["status for the session three"], (Status, Some(3))),
        (&["What is the status of session 12?"], (Status, Some(12))),
        (
            &["What's the status of session twelve?"],
            (Status, Some(12)),
        ),
        (&["give me the status of session one"], (Status, Some(1))),
        (
            &["please tell me the status of session 4"],
            (Status, Some(4)),
        ),
        (
            &["Could you show me the status of session 4, please?"],
            (Status, Some(4)),
        ),
        // A briefing.
        (&["brief"], (Brief, None)),
        (&["brief me"], (Brief, None)),
        (&["Brief me on session 2."], (Brief, Some(2))),
        (&["briefing on session two"], (Brief, Some(2))),
        (&["Give me a briefing about session 7"], (Brief, Some(7))),
        // Going to a session.
        (&["go to session 5"], (Navigate, Some(5))),
        (&["Switch to session five."], (Navigate, Some(5))),
        (&["open session 6"], (Navigate, Some(6))),
        (&["show me session 6"], (Navigate, Some(6))),
        (&["take me to the session six"], (Navigate, Some(6))),
        // Closing a session: a statement that names the session.
        (&["close session 3"], (CloseSession, Some(3))),
        (&["Close session three."], (CloseSession, Some(3))),
        (&["close the session twelve"], (CloseSession, Some(12))),
        (&["Close session twenty-three!"], (CloseSession, Some(23))),
        (&["please close session 4"], (CloseSession, Some(4))),
        (&["Close session 4, please."], (CloseSession, Some(4))),
        (&["close session", "three"], (CloseSession, Some(3))),
        // Numbers: digits, words, and a ten with a unit, with its hyphen written as a hyphen or
        // left out.
        (&["status session 0"], (Status, Some(0))),
        (&["status session twenty"], (Status, Some(20))),
        (&["status session twenty-three"], (Status, Some(23))),
        (&["status session twenty three"], (Status, Some(23))),
        (&["status session ninety nine"], (Status, Some(99))),
        (&["status session 104"], (Status, Some(104))),
        (&["status session twenty\u{2011}three"], (Status, Some(23))),
        (&["status session twenty\u{2010}three"], (Status, Some(23))),
        (
            &["What\u{02bc}s the status of session 3"],
            (Status, Some(3)),
        ),
        // Said in pieces: the fragments are one utterance, and a piece may end in the hyphen.
        (&["status of", "session", "three"], (Status, Some(3))),
        (&["Go to", "session 5."], (Navigate, Some(5))),
        (&["status of session twenty-", "three"], (Status, Some(23))),
        // Marks that end what was said cost nothing: a quotation round all of it, the stop of a
        // sentence, a stop standing alone at the end, an apostrophe in a word written straight or
        // curly, and courtesies with a stop beside them.
        (&["\u{201c}Status of session 3.\u{201d}"], (Status, Some(3))),
        (&["\"open session 6.\""], (Navigate, Some(6))),
        (
            &["What\u{2019}s the status of session 3"],
            (Status, Some(3)),
        ),
        (&["status of session twenty-three."], (Status, Some(23))),
        (&["whats the status of session 3"], (Status, Some(3))),
        (&["status of session 3 ."], (Status, Some(3))),
        (&["status of session 3", "?"], (Status, Some(3))),
        (
            &["Please, show me the status of session 4"],
            (Status, Some(4)),
        ),
        (&["Please. Open session 6."], (Navigate, Some(6))),
    ];
    for (texts, expected) in reads {
        assert_eq!(read(texts), Ok(*expected), "{texts:?}");
    }

    let refused: &[(&[&str], Misread)] = &[
        // Not a request at all.
        (&["hello"], Misread::NotARequest),
        (&["session three"], Misread::NotARequest),
        (&["go to"], Misread::NotARequest),
        (&["open"], Misread::NotARequest),
        (&["status please session three"], Misread::NotARequest),
        // A second request, or more than one: the whole utterance has to be the request.
        (&["status session three and close it"], Misread::NotARequest),
        (&["status session 3 4"], Misread::NotARequest),
        (
            &["brief me on session two then go to session three"],
            Misread::NotARequest,
        ),
        (&["status session twenty ten"], Misread::NotARequest),
        // A close is a statement and names its session: a question is not read, whether it is
        // marked or only asked, wherever the mark stands, and neither is a close that names none
        // or a stop that cuts it in two.
        (&["close session three?"], Misread::NotARequest),
        (&["Close session 3 ?"], Misread::NotARequest),
        (&["close session three", "?"], Misread::NotARequest),
        (&["close session 3?!"], Misread::NotARequest),
        (&["close session 3\u{ff1f}"], Misread::NotARequest),
        (&["can you close session three"], Misread::NotARequest),
        (
            &["Could you close session 3, please?"],
            Misread::NotARequest,
        ),
        (&["would you please close session 3"], Misread::NotARequest),
        (&["please, could you close session 3"], Misread::NotARequest),
        (&["close"], Misread::NotARequest),
        (&["close."], Misread::NotARequest),
        (&["close. Session three"], Misread::NotARequest),
        (&["close session three. Session four"], Misread::NotARequest),
        (&["close session", "?"], Misread::NotARequest),
        (&["close the session"], Misread::UnreadableNumber),
        (&["close session"], Misread::UnreadableNumber),
        (&["close session banana"], Misread::UnreadableNumber),
        (&["close session 3.5"], Misread::UnreadableNumber),
        (
            &["close session three and open session four"],
            Misread::NotARequest,
        ),
        (&["don't close session three"], Misread::NotARequest),
        (&["do not close session 3"], Misread::NotARequest),
        (&["close it"], Misread::NotARequest),
        (&["close this session"], Misread::NotARequest),
        (&["close session number three"], Misread::UnreadableNumber),
        // Negation and every word the grammar does not hold.
        (
            &["do not give me the status of session three"],
            Misread::NotARequest,
        ),
        (&["don't brief me"], Misread::NotARequest),
        (&["never go to session 2"], Misread::NotARequest),
        (&["run the tests in session three"], Misread::NotARequest),
        (&["status of the other session"], Misread::NotARequest),
        // A sign or a point beside a number changes what it says, and is never dropped.
        (&["open session -3"], Misread::UnreadableNumber),
        (&["open session .3"], Misread::UnreadableNumber),
        (&["status session 3.5"], Misread::UnreadableNumber),
        (&["status session 1,000"], Misread::UnreadableNumber),
        (&["status session +3"], Misread::UnreadableNumber),
        (&["go to session 3/4"], Misread::UnreadableNumber),
        (&["status session - 3"], Misread::UnreadableNumber),
        (&["open session ."], Misread::UnreadableNumber),
        (&["open session .", "3"], Misread::UnreadableNumber),
        (&["open session (", "3)"], Misread::UnreadableNumber),
        (&["status session 3'4"], Misread::UnreadableNumber),
        (&["status session 1\u{2019}000"], Misread::UnreadableNumber),
        (&["status session #3"], Misread::UnreadableNumber),
        // A point or a comma with no space after it is how a decimal or a thousand is written, so
        // "3,please" is no number followed by a word.
        (&["status session 3,please"], Misread::UnreadableNumber),
        // A mark that is neither a stop nor a quotation mark nor a bracket stays a word, wherever it
        // stands.
        (&["status session 3 -"], Misread::NotARequest),
        (&["status \u{2014} session 3"], Misread::NotARequest),
        // A number that cannot be read.
        (&["status session"], Misread::UnreadableNumber),
        (&["status session banana"], Misread::UnreadableNumber),
        (&["go to session"], Misread::UnreadableNumber),
        (
            &["status session 99999999999999999999999"],
            Misread::UnreadableNumber,
        ),
        (&["status session thirty zero"], Misread::NotARequest),
        // A mark between a ten and its unit makes two numbers, never twenty-three.
        (&["open session twenty.", "Three."], Misread::NotARequest),
        (&["open session twenty, three"], Misread::NotARequest),
        (&["open session twenty (three)"], Misread::NotARequest),
        (&["open session twenty - three"], Misread::NotARequest),
        // A number said in words and left unfinished is no number: a hyphen that runs on to
        // nothing, to a word that is not a unit, or a trailing off. A hyphen that a fragment ends
        // in runs on into the next, and what it runs on to decides.
        (&["open session twenty-"], Misread::UnreadableNumber),
        (&["go to session twenty- please"], Misread::UnreadableNumber),
        (
            &["go to session twenty-", "please"],
            Misread::UnreadableNumber,
        ),
        (
            &["status of session forty-", "Please."],
            Misread::UnreadableNumber,
        ),
        (
            &["brief me on session ninety-", "please?"],
            Misread::UnreadableNumber,
        ),
        (&["go to session twenty-please"], Misread::UnreadableNumber),
        (&["go to session twenty-ten"], Misread::UnreadableNumber),
        (&["open session twenty\u{2026}"], Misread::UnreadableNumber),
        // A hyphen is no space: only a ten and a unit are written with one.
        (&["go-to session 3"], Misread::NotARequest),
        // Only a ten, a hyphen and a unit from one to nine make a hyphenated number.
        (&["open session -three"], Misread::UnreadableNumber),
        (&["open session twenty-three-"], Misread::UnreadableNumber),
        (
            &["open session twenty-three-four"],
            Misread::UnreadableNumber,
        ),
        (&["open session twenty-zero"], Misread::UnreadableNumber),
        (&["open session twenty--three"], Misread::UnreadableNumber),
        (&["open session 20-three"], Misread::UnreadableNumber),
        (&["open session twenty-3"], Misread::UnreadableNumber),
        // Nothing inside a token is removed: an apostrophe in a number word leaves no number.
        (&["status session thr'ee"], Misread::UnreadableNumber),
        // Several marks together are no stop, and a mark after a number that is not one stays in it.
        (&["status session 3.."], Misread::UnreadableNumber),
        (
            &["what's the status of session 3?!"],
            Misread::UnreadableNumber,
        ),
        (&["status of session 3\u{2026}"], Misread::UnreadableNumber),
        (&["status session 3-"], Misread::UnreadableNumber),
        (&["status session 3+"], Misread::UnreadableNumber),
        (&["status session 3%"], Misread::UnreadableNumber),
        // A mark after a number, or between the letters of a word, that is neither a stop nor a
        // closing quotation or bracket says something else (a prime, an acute accent, a unit), and
        // the number is not read.
        (&["status of session 3\u{2032}"], Misread::UnreadableNumber),
        (&["status of session 3\u{00b4}"], Misread::UnreadableNumber),
        (
            &["open session 3\u{2032}\u{2032}"],
            Misread::UnreadableNumber,
        ),
        (
            &["go to session twenty-three\u{2032}"],
            Misread::UnreadableNumber,
        ),
        (
            &["status of session 3\u{2032} please"],
            Misread::UnreadableNumber,
        ),
        (
            &["What\u{00b4}s the status of session 3"],
            Misread::NotARequest,
        ),
        // A bracket round a number sets it apart from the word before it.
        (&["\"Open session (6)\""], Misread::UnreadableNumber),
    ];
    for (texts, expected) in refused {
        assert_eq!(read(texts), Err(*expected), "{texts:?}");
    }
}

/// KR-REQ-15.11: no mark disappears from between the words that name a session, whatever the mark,
/// whatever number is said and however the transcript spaces it, so that the session read is never
/// one the person did not say. The only thing joined across a mark is the hyphen of a ten and its
/// unit.
#[test]
fn a_mark_in_or_beside_a_number_leaves_no_number() {
    const MARKS: &[&str] = &[
        "(", "\"", "'", "\u{201c}", "\u{2018}", "\u{201d}", "\u{2019}", ".", ",", ";", ":", "!",
        "?", "-", "+", "/", "\\", "*", "_", "~", "#", "%", "\u{2026}", "\u{2013}", "\u{2014}",
        "\u{2011}", "\u{2010}", ")", "\u{00b4}", "\u{02bc}", "\u{2032}", "\u{2033}",
    ];
    // Marks that are neither a stop nor a closing quotation or bracket: at the end of what was said
    // they stay in the last word, which is then no number.
    const NOT_CLOSING: &[&str] = &[
        "-", "+", "/", "\\", "*", "_", "~", "#", "%", "\u{2026}", "\u{2013}", "\u{2014}",
        "\u{2011}", "\u{2010}", "\u{00b4}", "\u{2032}", "\u{2033}", "(",
    ];
    const HYPHENS: &[&str] = &["-", "\u{2010}", "\u{2011}"];
    for (first, second) in [("3", "3"), ("twenty", "three")] {
        for mark in NOT_CLOSING {
            let utterance = format!("open session {first}{mark}");
            assert!(
                read(&[&utterance]).is_err(),
                "{utterance:?} names no session"
            );
            let utterance = format!("open session {first} {second}{mark}");
            assert!(
                read(&[&utterance]).is_err(),
                "{utterance:?} names no session"
            );
        }
        for mark in MARKS {
            // "twenty-three" is the one number written across a mark.
            let one_number = first == "twenty" && HYPHENS.contains(mark);
            let mut utterances = vec![
                format!("open session {mark}{first}"),
                format!("open session {first} {mark} {second}"),
                format!("open session {first}{mark} {second}"),
                format!("open session {first} {mark}{second}"),
            ];
            if !one_number {
                utterances.push(format!("open session {first}{mark}{second}"));
            }
            for utterance in utterances {
                assert!(
                    read(&[&utterance]).is_err(),
                    "{utterance:?} names no session"
                );
            }
            // The same across the boundary of two fragments.
            if !one_number {
                assert!(
                    read(&[&format!("open session {first}{mark}"), second]).is_err(),
                    "{first}{mark} then {second} names no session"
                );
            }
            assert!(
                read(&[&format!("open session {mark}"), first]).is_err(),
                "{mark:?} then {first} names no session"
            );
        }
    }
}

/// KR-REQ-15.21: the forms of a composition, in digits and in words and across fragments, read as
/// a prompt for a session with the text as it was said, and the rules that keep its text data.
#[test]
fn a_composition_reads_the_session_and_the_text_as_said() {
    let reads: &[(&[&str], (u64, &str))] = &[
        (
            &["tell session 3 to fix the failing test"],
            (3, "fix the failing test"),
        ),
        (
            &["Tell session three to Fix the Build."],
            (3, "Fix the Build"),
        ),
        (
            &["ask session twenty one to add a test"],
            (21, "add a test"),
        ),
        (
            &["ask session twenty-one to add a test"],
            (21, "add a test"),
        ),
        (&["please tell session 4 to rebase"], (4, "rebase")),
        (
            &["write a prompt for session 5 saying fix it"],
            (5, "fix it"),
        ),
        (
            &["Compose a prompt for session 5 that says, fix it."],
            (5, "fix it"),
        ),
        (
            &["compose a prompt for session five to say \"fix it\""],
            (5, "fix it"),
        ),
        // A fragment boundary and a hyphen split across fragments.
        (
            &["tell session", "three to fix", "the build"],
            (3, "fix the build"),
        ),
        (&["ask session twenty-", "three to fix it"], (23, "fix it")),
        // The text keeps its case, its inner marks and a "please" at its end.
        (
            &["tell session 3 to Fix it, then run: make test, please"],
            (3, "Fix it, then run: make test, please"),
        ),
        // A request inside the text stays text: it closes nothing.
        (
            &["tell session 3 to close session 3"],
            (3, "close session 3"),
        ),
        (
            &["tell session 3 to send it to session 4"],
            (3, "send it to session 4"),
        ),
        // Marks round the whole text come off in pairs, and only when they surround all of it.
        (&["tell session 3 to (fix it)"], (3, "fix it")),
        (
            &["tell session 3 to (fix it) and (test it)"],
            (3, "(fix it) and (test it)"),
        ),
        (
            &["tell session 3 to \"fix it\" and \"test it\""],
            (3, "\"fix it\" and \"test it\""),
        ),
    ];
    for (texts, (number, text)) in reads {
        assert_eq!(
            composed(texts).expect("a composition"),
            (*number, (*text).to_owned()),
            "{texts:?}"
        );
    }

    // What is no composition: no name, no joining word, no text, a question, a second name, a
    // number that cannot be read, and a lead the grammar does not hold.
    let refused: &[&[&str]] = &[
        &["tell session 3"],
        &["tell session 3 to"],
        &["tell session 3 to ..."],
        &["tell session 3, fix it"],
        &["tell session 3 fix it"],
        &["tell me to fix it"],
        &["tell this session to fix it"],
        &["ask the session to fix it"],
        &["write a prompt saying fix it"],
        &["write a prompt for session 3 fix it"],
        &["write a prompt for session twenty one fix it"],
        &["compose a prompt for session 3"],
        &["tell session 3 to fix it?"],
        &["tell session 3 to fix it, will you?"],
        &["could you tell session 3 to fix it"],
        &["can you ask session 3 to fix it"],
        &["session 3, fix it"],
    ];
    for texts in refused {
        assert!(interpreted(texts).is_err(), "{texts:?} was read");
    }
    assert_eq!(
        interpreted(&["tell session banana to fix it"]).expect_err("no number"),
        Misread::UnreadableNumber
    );
}

/// KR-REQ-15.21: the forms of a confirmation, each naming the session, said whole.
#[test]
fn a_confirmation_reads_the_session_it_names() {
    let reads: &[(&[&str], u64)] = &[
        (&["send it to session 3"], 3),
        (&["Send it to session three."], 3),
        (&["submit it to session 12"], 12),
        (&["send that to the session twenty-one"], 21),
        (&["send the prompt to session 4"], 4),
        (&["submit the draft to session four"], 4),
        (&["yes, send it to session 3"], 3),
        (&["Yeah submit it to session 3"], 3),
        (&["okay send it to session 3"], 3),
        (&["ok, send the draft to session 7"], 7),
        (&["send it to session 3 please"], 3),
        (&["please send it to session 3"], 3),
        (&["send it to session 3, please."], 3),
        (&["send it", "to session", "three"], 3),
    ];
    for (texts, number) in reads {
        assert_eq!(
            confirmed(texts).expect("a confirmation"),
            *number,
            "{texts:?}"
        );
    }
}

/// KR-REQ-15.21: what is no clear confirmation that names the destination. Each refusal sits beside
/// the positive control above, so a grammar that reads nothing cannot pass it; a confirmation that
/// names no session is its own answer, and anything said beside one is no confirmation.
#[test]
fn no_unclear_or_unnamed_confirmation_is_read() {
    assert_eq!(confirmed(&["send it to session 3"]), Ok(3));
    let unnamed: &[&[&str]] = &[
        &["yes"],
        &["yeah"],
        &["okay"],
        &["Yes."],
        &["send it"],
        &["okay send it"],
        &["yes, submit the prompt"],
        &["send it to this session"],
        &["send it to that session"],
        &["send it to that one"],
        &["send it to the session"],
        &["send it to session"],
    ];
    for texts in unnamed {
        assert_eq!(
            interpreted(texts).expect_err("names no session"),
            Misread::NoDestination,
            "{texts:?}"
        );
    }
    let not_clear: &[&[&str]] = &[
        // Negated, hedged, asked, or with a second request or a second name.
        &["do not send it to session 3"],
        &["don't send it to session 3"],
        &["no, send it to session 4"],
        &["maybe send it to session 3"],
        &["should I send it to session 3"],
        &["send it to session 3?"],
        &["Send it to session 3, right?"],
        &["could you send it to session 3"],
        &["would you submit it to session 3"],
        &["send it to session 3 and session 4"],
        &["send it to session 3 and 4"],
        &["send it to session 3 or 4"],
        &["send it to session 3 and close session 3"],
        &["send it to session 3 now"],
        &["send it to session 3 yes"],
        &["send it to session 3 then status"],
        &["yes yes send it to session 3"],
        &["I confirm"],
        &["confirm, session 3"],
        &["do it"],
        &["submit the prompt fix the failing test to session three"],
        // Fragments of two sentences: the whole utterance has to be the confirmation.
        &["status of session 3", "send it to session 3"],
        &["send it to session 3", "close session 3"],
    ];
    for texts in not_clear {
        let refused = interpreted(texts).expect_err("no clear confirmation");
        assert_ne!(refused, Misread::NoDestination, "{texts:?}");
    }
    assert_eq!(
        interpreted(&["send it to session banana"]).expect_err("no number"),
        Misread::UnreadableNumber
    );
}

/// KR-REQ-15.21: an approval decision needs the verified request's details and an explicit answer.
/// The host reads no spoken form of one, and no sentence that sounds like an answer is a request.
#[test]
fn no_spoken_form_answers_an_approval() {
    let sounds_like_one: &[&[&str]] = &[
        &["approve the request"],
        &["approve"],
        &["yes, allow it"],
        &["allow once"],
        &["deny the request"],
        &["no, do not allow it"],
        &["submit", "to session 3"],
        &["session 3, run the tests"],
        // A request the grammar holds, with a prompt or a confirmation said beside it: the whole
        // utterance has to be the request.
        &["status of session 3 and send it to session 3"],
        &["go to session 3, yes send it"],
        &["close session 3 and submit the prompt"],
    ];
    for texts in sounds_like_one {
        assert!(
            interpreted(texts).is_err(),
            "{texts:?} was read as a request"
        );
    }
}
