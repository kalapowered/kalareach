//! The line a control daemon writes to its log when it refuses to start, and that the command that
//! started it reads back.
//!
//! A daemon that refuses to start has nothing to answer on, so a command that waits for it would
//! wait out its whole bound. The daemon writes its reason as one line of a fixed grammar, naming its
//! own process, and the command stops waiting at once and says the reason. Refusing to start is
//! final for that process: a daemon that is only waiting, or that lost the environment to another
//! daemon, writes no such line.

/// What every line the daemon writes for a refused start begins with.
pub const START_REFUSAL_PREFIX: &str = "kr-controller: refused to start ";

/// The longest reason a line carries, in bytes, its cut mark included.
pub const START_REFUSAL_REASON_BOUND: usize = 1024;

/// What ends a reason that was cut at the bound, so that a person who reads it knows that the
/// daemon said more: the daemon writes its whole reason to its log as a line of its own just before
/// this one.
pub const START_REFUSAL_CUT_MARK: &str = " [...]";

/// What a line carries when the daemon gave no reason.
const NO_REASON: &str = "no reason was given";

/// The key that names the process which wrote the line.
const DAEMON_KEY: &str = "daemon=";

/// What separates the line's field from its reason.
const REASON_SEPARATOR: &str = " -- ";

/// The one line a control daemon writes to its log when it refuses to start.
///
/// `kr-controller: refused to start daemon=<own pid> -- <reason>`. The reason is the daemon's own
/// words for a person: one line, no control character, at most
/// [`START_REFUSAL_REASON_BOUND`] bytes and ending in [`START_REFUSAL_CUT_MARK`] where it was cut,
/// which [`Self::new`] makes of any text and [`Self::parse`] holds a line to.
#[derive(Clone, PartialEq, Eq)]
pub struct StartRefusalLine {
    daemon: u32,
    reason: String,
}

impl StartRefusalLine {
    /// The refusal of process `daemon`, with `reason` made one bounded line: controls replaced by
    /// spaces, the ends trimmed, and, past the bound, cut on a character boundary and ended with
    /// the cut mark.
    #[must_use]
    pub fn new(daemon: u32, reason: &str) -> Self {
        let mut reason: String = reason
            .chars()
            .map(|character| {
                if character.is_control() {
                    ' '
                } else {
                    character
                }
            })
            .collect::<String>()
            .trim()
            .to_owned();
        if reason.len() > START_REFUSAL_REASON_BOUND {
            let mut end = START_REFUSAL_REASON_BOUND - START_REFUSAL_CUT_MARK.len();
            while !reason.is_char_boundary(end) {
                end -= 1;
            }
            reason.truncate(end);
            reason.truncate(reason.trim_end().len());
            reason.push_str(START_REFUSAL_CUT_MARK);
        }
        if reason.is_empty() {
            NO_REASON.clone_into(&mut reason);
        }
        Self { daemon, reason }
    }

    /// The process that wrote the line.
    #[must_use]
    pub const fn daemon(&self) -> u32 {
        self.daemon
    }

    /// The daemon's own words for why it did not start.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// The line, without its end.
    #[must_use]
    pub fn written(&self) -> String {
        format!(
            "{START_REFUSAL_PREFIX}{DAEMON_KEY}{}{REASON_SEPARATOR}{}",
            self.daemon, self.reason
        )
    }

    /// The record a line holds, or `None` for a line that is not exactly what [`Self::written`]
    /// makes: another prefix, a process number that is not written as `written` writes it, no
    /// reason, or a reason that is not what [`Self::new`] makes of itself (longer than the bound,
    /// holding a control character, or not trimmed).
    #[must_use]
    pub fn parse(line: &str) -> Option<Self> {
        let rest = line
            .strip_prefix(START_REFUSAL_PREFIX)?
            .strip_prefix(DAEMON_KEY)?;
        let (daemon, reason) = rest.split_once(REASON_SEPARATOR)?;
        let parsed = Self::new(daemon.parse().ok()?, reason);
        (parsed.written() == line).then_some(parsed)
    }
}

impl std::fmt::Debug for StartRefusalLine {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StartRefusalLine")
            .field("daemon", &self.daemon)
            .field("reason_bytes", &self.reason.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_round_trips() {
        let line = StartRefusalLine::new(4242, "this daemon did not start: the work is elsewhere");
        let written = line.written();
        assert_eq!(
            written,
            "kr-controller: refused to start daemon=4242 -- this daemon did not start: the work \
             is elsewhere"
        );
        assert_eq!(StartRefusalLine::parse(&written), Some(line));
    }

    #[test]
    fn a_reason_is_one_bounded_line() {
        let long = format!("é{}", "x".repeat(START_REFUSAL_REASON_BOUND * 2));
        let line = StartRefusalLine::new(1, &format!("  first\nsecond\u{1b}[31m {long}  "));
        assert!(line.reason().len() <= START_REFUSAL_REASON_BOUND);
        assert!(line.reason().starts_with("first second [31m "));
        assert!(!line.reason().chars().any(char::is_control));
        assert!(!line.written().contains('\n'));
        assert_eq!(StartRefusalLine::parse(&line.written()), Some(line));

        // The place where the cut falls is inside a three-byte character, so the cut must step back
        // to the character's start.
        let multibyte = "€".repeat(START_REFUSAL_REASON_BOUND);
        assert!(
            !multibyte.is_char_boundary(START_REFUSAL_REASON_BOUND - START_REFUSAL_CUT_MARK.len())
        );
        let cut = StartRefusalLine::new(1, &multibyte);
        assert!(cut.reason().len() <= START_REFUSAL_REASON_BOUND);
        let kept = cut
            .reason()
            .strip_suffix(START_REFUSAL_CUT_MARK)
            .expect("a cut reason ends with the cut mark");
        assert!(!kept.is_empty() && kept.chars().all(|character| character == '€'));
        assert_eq!(StartRefusalLine::parse(&cut.written()), Some(cut));

        assert_eq!(StartRefusalLine::new(1, " \n\t ").reason(), NO_REASON);
    }

    #[test]
    fn a_reason_is_cut_at_the_bound_with_a_mark_and_only_past_it() {
        let at_the_bound = "y".repeat(START_REFUSAL_REASON_BOUND);
        let whole = StartRefusalLine::new(1, &at_the_bound);
        assert_eq!(whole.reason(), at_the_bound);

        let past = format!("{at_the_bound}z");
        let cut = StartRefusalLine::new(1, &past);
        assert_eq!(cut.reason().len(), START_REFUSAL_REASON_BOUND);
        let kept = cut
            .reason()
            .strip_suffix(START_REFUSAL_CUT_MARK)
            .expect("a reason past the bound ends with the cut mark");
        assert!(past.starts_with(kept));
        assert!(!cut.reason().contains('z'));
        // The line a cut reason gives is what a reader takes back, and cutting it again changes
        // nothing.
        assert_eq!(StartRefusalLine::parse(&cut.written()).as_ref(), Some(&cut));
        assert_eq!(StartRefusalLine::new(1, cut.reason()), cut);
    }

    #[test]
    fn a_line_outside_the_grammar_is_refused() {
        let good = "kr-controller: refused to start daemon=7 -- a reason";
        assert!(StartRefusalLine::parse(good).is_some());
        for line in [
            "",
            "kr-controller: refused to start",
            "kr-controller: refused to start daemon=7",
            "kr-controller: refused to start daemon=7 -- ",
            "kr-controller: refused to start daemon= -- a reason",
            "kr-controller: refused to start daemon=-7 -- a reason",
            "kr-controller: refused to start daemon=+7 -- a reason",
            "kr-controller: refused to start daemon=007 -- a reason",
            "kr-controller: refused to start daemon=7x -- a reason",
            "kr-controller: refused to start daemon=99999999999 -- a reason",
            "kr-controller: refused to start pid=7 -- a reason",
            "kr-controller: refused to start daemon=7 -- a reason ",
            "kr-controller: refused to start daemon=7 --  a reason",
            "kr-controller: refused to start daemon=7 -- a\u{1b}reason",
            "kr-controller: could not start: a reason",
            "kr-controller: another control daemon already owns environment 7",
            " kr-controller: refused to start daemon=7 -- a reason",
        ] {
            assert_eq!(StartRefusalLine::parse(line), None, "{line:?}");
        }
        let too_long = format!(
            "{START_REFUSAL_PREFIX}daemon=7 -- {}",
            "x".repeat(START_REFUSAL_REASON_BOUND + 1)
        );
        assert_eq!(StartRefusalLine::parse(&too_long), None);
    }

    #[test]
    fn the_debug_form_holds_no_reason() {
        let line = StartRefusalLine::new(3, "a secret reason");
        let said = format!("{line:?}");
        assert!(said.contains("daemon: 3"), "{said}");
        assert!(!said.contains("secret"), "{said}");
    }
}
