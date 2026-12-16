//! The batch that pastes the path of an uploaded file into a session's terminal.
//!
//! The host reads a file's path from the upload's own record and writes it to the terminal as one
//! bracketed paste: the start delimiter, the path quoted as a single word for a shell, the end
//! delimiter, and nothing after it, so no Enter. A path reaches the terminal only as this batch,
//! and a batch is made only from a path that can be quoted: one with no control character in it.
//!
//! The batch is bytes that the terminal's writer takes as it takes any other input. This module
//! decides what the bytes are and nothing about when they are written.

use std::fmt;

use kr_protocol::paste::PasteReason;

use crate::error::{Result, WorkerError};
use crate::input::{PASTE_END, PASTE_START};

/// The bytes of one pasted path: the path in single quotes, framed as one bracketed paste.
///
/// A single quote inside the path is written as a quote that ends the word, an escaped quote and a
/// quote that opens it again, which is the one form that every shell the host pastes for reads as
/// the quote itself. The path stands nowhere else: the value prints its length and no more.
#[derive(Clone, PartialEq, Eq)]
pub struct PastePath {
    batch: Vec<u8>,
}

impl PastePath {
    /// Quotes `path` and frames it as one paste.
    ///
    /// A control character is one of the C0 characters, DEL, or a character from U+0080 to U+009F.
    /// It is found by looking at the path's characters and never at its bytes, so a character whose
    /// UTF-8 form holds bytes in that range is no control character. A path with none of them is
    /// quoted whatever else it holds: spaces, quotes, dollar signs and characters outside ASCII
    /// are all inside the quotes.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::Paste`] with [`PasteReason::PathNotPastable`] for an empty path, a
    /// path with a control character, and a path whose batch is longer than one input frame may
    /// be.
    pub fn new(path: &str) -> Result<Self> {
        if path.is_empty() || path.chars().any(char::is_control) {
            return Err(WorkerError::Paste(PasteReason::PathNotPastable));
        }
        let mut batch = Vec::with_capacity(path.len() + PASTE_START.len() + PASTE_END.len() + 2);
        batch.extend_from_slice(PASTE_START);
        batch.push(b'\'');
        for character in path.chars() {
            if character == '\'' {
                batch.extend_from_slice(b"'\\''");
            } else {
                let mut encoded = [0_u8; 4];
                batch.extend_from_slice(character.encode_utf8(&mut encoded).as_bytes());
            }
        }
        batch.push(b'\'');
        batch.extend_from_slice(PASTE_END);
        if batch.len() > kr_protocol::limits::MAX_INPUT_FRAME_LEN {
            return Err(WorkerError::Paste(PasteReason::PathNotPastable));
        }
        Ok(Self { batch })
    }

    /// The bytes to write: the start delimiter, the quoted path and the end delimiter.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.batch
    }
}

impl fmt::Debug for PastePath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PastePath")
            .field("len", &self.batch.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch_of(path: &str) -> Vec<u8> {
        PastePath::new(path)
            .expect("a path with no control character is quoted")
            .bytes()
            .to_vec()
    }

    fn framed(inner: &[u8]) -> Vec<u8> {
        let mut framed = PASTE_START.to_vec();
        framed.extend_from_slice(inner);
        framed.extend_from_slice(PASTE_END);
        framed
    }

    fn refused(path: &str) -> bool {
        matches!(
            PastePath::new(path),
            Err(WorkerError::Paste(PasteReason::PathNotPastable))
        )
    }

    /// A path is one single-quoted word inside one bracketed paste, with nothing after the end
    /// delimiter: no Enter and no space.
    #[test]
    fn a_path_is_one_single_quoted_word_framed_as_one_paste() {
        assert_eq!(
            batch_of("/state/transfers/ab/complete/cd.png"),
            framed(b"'/state/transfers/ab/complete/cd.png'")
        );
        let batch = batch_of("/a/b");
        assert!(batch.starts_with(b"\x1b[200~'"));
        assert!(batch.ends_with(b"'\x1b[201~"));
    }

    /// What a shell would read inside double quotes or bare stays inside the single quotes.
    #[test]
    fn spaces_and_shell_characters_stay_inside_the_quotes() {
        assert_eq!(
            batch_of("/my files/$HOME/`x` & (y);*"),
            framed(b"'/my files/$HOME/`x` & (y);*'")
        );
    }

    /// A single quote inside the path ends the quoted word, is written escaped, and opens the
    /// word again.
    #[test]
    fn a_single_quote_inside_the_path_is_written_as_the_measured_form() {
        assert_eq!(batch_of("/it's"), framed(b"'/it'\\''s'"));
        assert_eq!(batch_of("'"), framed(b"''\\'''"));
        assert_eq!(batch_of("a''b"), framed(b"'a'\\'''\\''b'"));
    }

    /// Characters outside ASCII pass whole, whatever their bytes are: the check reads characters,
    /// and a UTF-8 sequence whose bytes lie between 0x80 and 0x9F is not a control character.
    #[test]
    fn characters_outside_ascii_pass_and_are_not_read_as_their_bytes() {
        // U+00E9 is the bytes C3 A9, U+0161 is C5 A1, U+3042 is E3 81 82, and U+1F600 is
        // F0 9F 98 80: the last holds a byte in the C1 range and is no control character.
        for path in [
            "/caf\u{e9}",
            "/\u{161}",
            "/\u{3042}",
            "/\u{1f600}",
            "/\u{a0}x",
        ] {
            let batch = batch_of(path);
            assert_eq!(batch, framed(format!("'{path}'").as_bytes()), "{path:?}");
        }
    }

    /// Each control character refuses on its own: every C0 character, DEL, and every character
    /// from U+0080 to U+009F, at the start, in the middle and at the end of an ordinary path.
    #[test]
    fn each_control_character_refuses_the_path() {
        let controls = (0x00_u32..=0x1f).chain(0x7f..=0x9f);
        for code in controls {
            let control = char::from_u32(code).expect("a control character is a character");
            for path in [
                format!("{control}/a"),
                format!("/a{control}b"),
                format!("/a{control}"),
            ] {
                assert!(refused(&path), "U+{code:04X} in {path:?} was quoted");
            }
        }
    }

    /// The characters just outside the control ranges pass: space below them and U+00A0 above.
    #[test]
    fn the_characters_next_to_the_control_ranges_pass() {
        for path in ["/ ", "/~", "/\u{a0}"] {
            assert!(!refused(path), "{path:?} was refused");
        }
    }

    /// The end delimiter cannot be inside a quoted path: it holds a control character.
    #[test]
    fn a_path_that_would_end_the_paste_early_is_refused() {
        assert!(refused("/a\x1b[201~/b"));
        assert!(refused("/a\n/b"));
    }

    /// An empty path and a path that makes a batch longer than one input frame refuse; the longest
    /// path that fits is quoted.
    #[test]
    fn an_empty_path_and_a_path_too_long_for_one_frame_are_refused() {
        assert!(refused(""));
        let overhead = PASTE_START.len() + PASTE_END.len() + 2;
        let fits = "a".repeat(kr_protocol::limits::MAX_INPUT_FRAME_LEN - overhead);
        assert_eq!(
            batch_of(&fits).len(),
            kr_protocol::limits::MAX_INPUT_FRAME_LEN
        );
        assert!(refused(&format!("{fits}a")));
        // A quote grows by three bytes, so a path that is short enough may still not fit.
        assert!(refused(&format!("{}'", &fits[..fits.len() - 2])));
    }

    /// The value shows how long the batch is and nothing of the path, so a log line or a failed
    /// assertion that prints it leaves the path out.
    #[test]
    fn the_debug_form_does_not_hold_the_path() {
        let path = PastePath::new("/state/secret-name/x.png").expect("quoted");
        let shown = format!("{path:?}");
        assert!(!shown.contains("secret-name"), "{shown}");
        assert!(shown.contains("len"), "{shown}");
    }
}
