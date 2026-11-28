//! The environment of a session's shell, read at its prompt a moment before the first typing.
//!
//! The harness hands a list of variables to `kr new`, and the host's worker keeps every name of it
//! but the ones the host owns. Nothing else shows what the shell really holds, so before the agent
//! is typed (and while no agent has run) the harness types lines at the shell's prompt. They print,
//! for each name the worker keeps, the name and a digest of the run's marker, the name and the
//! value together, and the names of the variables the shell exports. The harness reads the answer
//! from the window's own screen, computes the same digests from its own list, and refuses the
//! typing on a digest that differs, a name that is missing, an exported name the build list
//! forbids, or a name of its list that the host would drop.
//!
//! **No value appears anywhere.** A value is never on a command line, on the screen, in a file or
//! in a failure text: the shell's `printf` is a builtin, and the value goes to the digest program
//! on its standard input only. A failure names the variable and never a value. The digest is keyed
//! with the run's marker, so a secret has no digest of its own value alone.
//!
//! **The answer is read whole.** The screen holds [`kr_e2e_m1b::window::ROWS`] rows, so the names
//! are asked for in parts of at most [`PART_NAMES`], one row each, on a cleared screen; every part
//! ends with a row that carries its own number, and a part is read only after that row shows.
//! A part whose end row shows but which lacks the row of a name asked for was cut, and is refused,
//! never taken for a missing variable.
//!
//! What this proves is the shell's environment at its prompt, before any agent has run. It does
//! not prove what the agent reads later: a start of the agent, a startup file and the agent's own
//! children can all change it.

use std::fmt;

use kr_protocol::hostinfo::configuration::{host_owns_variable, platform_variable_name};

use crate::keys;

/// The word every row of an answer begins with, so that a row of it is not taken for anything else
/// the screen shows (the echo of the typed line included, which holds no row of this form).
pub const ROW: &str = "KRENV";

/// The most names one typed line asks for, so that its echo and its answer fit the screen.
pub const PART_NAMES: usize = 10;

/// How many characters of the digest an answer shows: 64 bits, keyed with the run's marker.
const DIGEST_CHARACTERS: usize = 16;

/// The shortest value whose appearance on the screen the check looks for.
pub const SHORTEST_VALUE_CHECKED: usize = 8;

/// The longest name the check reads, so that a row is one row of the screen.
const NAME_CHARACTERS: usize = 60;

/// The variable the shell integration exports for the line that is running and removes when the
/// next prompt shows: the capability the worker gives each accepted line, which `kr detach` reads.
/// A line runs without it when the worker answers late, and also when the worker answers in time
/// with no capability for the line (`shells/zsh/src/kr_bridge.c`, `kr_bridge_line_token`), so the
/// shell holds it at some typed lines of the check and not at others. The list of exported names
/// that the check counts and digests leaves this one name out, so that the parts of one reading
/// are one list whatever the answer to a line was; every other name is counted and compared as
/// before.
///
/// Leaving it out costs the forbidden-name check nothing: that check judges a name only by the
/// cleared patterns, and no pattern names a name that begins with [`keys::PRODUCT`], which this
/// one does (a case holds the two together).
pub const LINE_CAPABILITY: &str = "KR_DETACH_TOKEN";

/// How a failure begins when the shell's environment is not as the harness gave it.
pub const NOT_AS_GIVEN: &str = "the session's environment is not as the harness gave it:";

/// How the line a pass prints begins.
pub const PASSED: &str = "the session's environment, read at its prompt before the first typing:";

/// How a failure begins when the answer could not be read whole.
pub const NOT_READ_WHOLE: &str =
    "the session's environment could not be read whole before the first typing:";

/// How a failure begins when the harness's own list holds a name the host would drop.
pub const HOST_WOULD_DROP: &str = "the harness's list holds a name the host drops from a session:";

/// What the shell answers for one name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reading {
    /// The shell does not export the name.
    Missing,
    /// The first characters of the digest of the run's marker, the name and the value.
    Digest(String),
}

/// The digest the shell and the harness both compute: the first characters of the SHA-256 of the
/// run's marker, the name and the value, each followed by a zero byte but the value. The marker
/// is in it so that no digest stands for a value alone.
#[must_use]
pub fn digest(marker: &str, name: &str, value: &str) -> String {
    let mut bytes = Vec::with_capacity(marker.len() + name.len() + value.len() + 2);
    bytes.extend_from_slice(marker.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(name.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(value.as_bytes());
    short_hex_of(&bytes)
}

/// The first characters of the SHA-256 of `bytes`, in hex.
fn short_hex_of(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(64);
    for byte in kr_cbor::sha256(bytes) {
        text.push_str(&format!("{byte:02x}"));
    }
    text.truncate(DIGEST_CHARACTERS);
    text
}

/// What the parts of the answer about the exported names say of the whole list: how many names the
/// shell exports besides [`LINE_CAPABILITY`] and the digest of the whole sorted list of them, one
/// name to a line. Every part must say the same, and the names read must give the digest, so that
/// the parts are read as one list and not as pieces of lists that changed in between.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// How many names the shell exports, [`LINE_CAPABILITY`] not counted.
    pub total: usize,
    /// The digest of the sorted names, [`LINE_CAPABILITY`] not among them.
    pub digest: String,
}

/// The digest of `names`, as the shell makes it of the sorted list: one name to a line.
#[must_use]
pub fn snapshot_digest(names: &[String]) -> String {
    let mut bytes = Vec::new();
    for name in names {
        bytes.extend_from_slice(name.as_bytes());
        bytes.push(b'\n');
    }
    short_hex_of(&bytes)
}

/// Fails unless the `exported` names, all the parts read, are the list the shell digested.
///
/// # Errors
///
/// Returns that the names read are not the list the shell's digest stands for.
pub fn checks_the_snapshot(exported: &[String], snapshot: &Snapshot) -> Result<(), String> {
    if exported.len() == snapshot.total && snapshot_digest(exported) == snapshot.digest {
        Ok(())
    } else {
        Err(format!(
            "{NOT_READ_WHOLE} the names read are not the list the shell digested: the list of \
             exported names changed while the parts were read"
        ))
    }
}

/// The program the shell pipes the digest's input to, by its absolute path and started with an
/// emptied environment: `shasum` is a Perl script whose interpreter reads `PERL5LIB`, `PERL5OPT`
/// and other names of the session, which no name of the session may reach.
const fn digest_program() -> &'static str {
    if cfg!(target_os = "macos") {
        "/usr/bin/env -i /usr/bin/shasum -a 256"
    } else {
        "/usr/bin/env -i /usr/bin/sha256sum"
    }
}

/// The executables the digest program runs through, by their absolute paths: a function of the
/// session named for one of them would be run in place of it, with the value on its input.
const fn digest_executables() -> [&'static str; 2] {
    if cfg!(target_os = "macos") {
        ["/usr/bin/env", "/usr/bin/shasum"]
    } else {
        ["/usr/bin/env", "/usr/bin/sha256sum"]
    }
}

/// How a failure begins when the shell is in a state in which the check does not ask it for values.
pub const SHELL_REFUSED: &str = "the session's shell is in a state in which its environment is not asked for before the first \
     typing:";

/// The names the typed lines use for their own variables, which must not exist before a line is
/// typed: a line neither overwrites nor deletes a variable the shell had.
const OWN_VARIABLES: &str = "krenv_t krenv_d krenv_n krenv_r krenv_e krenv_i";

/// What a line that refuses prints, after the row word and `refused`: what the shell has.
const REFUSED: &str = "refused";

/// The test, in the typed lines, that a variable of the line's own name exists: made of parameter
/// expansions alone, so that no command is run before it.
fn own_variable_exists() -> String {
    let tests: Vec<String> = OWN_VARIABLES
        .split(' ')
        .map(|name| format!("${{+parameters[{name}]}}"))
        .collect();
    format!("\"{}\" == *'1'*", tests.join(""))
}

/// The words of the typed lines that an alias can stand for, in the order they are read: a shell
/// that has an alias with one of these names, or with the name of the program that digests a
/// value, gives the line another command to run.
const WORDS_OF_THE_LINES: &str =
    r"if|then|else|fi|for|in|do|done|always|print|builtin|unset|\{|\}|\[\[|\]\]";

/// The kinds of what a refusal names, each written `<kind>:<name>`.
const REFUSED_KINDS: [&str; 5] = ["function", "alias", "global-alias", "trap", "variable"];

/// Whether `word` is one a refusal row holds: a kind of [`REFUSED_KINDS`], a colon and a name.
fn is_a_refusal_word(word: &str) -> bool {
    word.split_once(':')
        .is_some_and(|(kind, name)| REFUSED_KINDS.contains(&kind) && !name.is_empty())
}

/// The parts of a typed line that refuse a shell before any value is expanded, which put in
/// `krenv_r` what the shell has that would give a value to something other than the digest
/// program: a function named `builtin` or for an executable the digest program runs through, an
/// alias named `builtin`, for a word the line is made of, or for such an executable, a global alias
/// (which applies to any word), and a `DEBUG`, `ZERR` or `ERR` trap (which runs between commands).
/// The tests are parameter expansions alone and their literal words are quoted, so that no command
/// is run before they are done; the trap builtin's list is read only where `builtin` is known not
/// to be a function or an alias, and no other state has been found.
fn refusal_checks() -> String {
    let [env, shasum] = digest_executables();
    let template = r#"krenv_r=; krenv_r="$krenv_r ${(j: :)${(@)${(@M)${(@k)functions}:#(builtin|@ENV@|@SHASUM@)}/#/function:}}"; krenv_r="$krenv_r ${(j: :)${(@)${(@M)${(@k)aliases}:#(@WORDS@|@ENV@|@SHASUM@)}/#/alias:}}"; [[ ${+functions[TRAPDEBUG]} == '1' ]] && krenv_r="$krenv_r trap:DEBUG"; [[ ${+functions[TRAPZERR]} == '1' ]] && krenv_r="$krenv_r trap:ZERR"; [[ ${+functions[TRAPERR]} == '1' ]] && krenv_r="$krenv_r trap:ERR"; [[ ${#galiases} != '0' ]] && krenv_r="$krenv_r global-alias:${(j:,:k)galiases}"; if [[ -z ${krenv_r// /} ]]; then krenv_r="$krenv_r ${(j: :)${(@)${(@M)${(@f)"$(builtin trap)"}:#* (DEBUG|ZERR|ERR)}/#* /trap:}}"; fi; "#;
    template
        .replace("@WORDS@", WORDS_OF_THE_LINES)
        .replace("@ENV@", env)
        .replace("@SHASUM@", shasum)
}

/// What the harness expects of the session's shell: the list it handed to `kr new`, less the names
/// the host owns, and what the build list forbids the shell to export.
///
/// It holds values, so what a print of it shows is the names.
pub struct Expected {
    marker_name: String,
    marker: String,
    kept: Vec<(String, String)>,
    cleared: Vec<String>,
    allowed: Vec<String>,
}

impl fmt::Debug for Expected {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Expected")
            .field("marker_name", &self.marker_name)
            .field(
                "names",
                &self.kept.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            )
            .field("cleared", &self.cleared)
            .field("allowed", &self.allowed)
            .finish_non_exhaustive()
    }
}

impl Expected {
    /// The expectation for the `list` handed to `kr new`, whose run is marked `marker` (name and
    /// value). `for_the_host` are the names the harness gives `kr` itself and the host drops from
    /// the session by design (the host's own directories, the terminal's identity); any other name
    /// of the list that the host owns would be dropped in silence and is refused. `cleared` are
    /// the build list's patterns for variables the shell may not export, except the names in
    /// `allowed`.
    ///
    /// # Errors
    ///
    /// Returns why, naming the variable and never a value: a name the host would drop, a name the
    /// check cannot ask the shell for, or a list that does not hold the run's marker.
    pub fn new(
        list: &[(String, String)],
        marker: (&str, &str),
        for_the_host: &[String],
        cleared: &[String],
        allowed: &[String],
    ) -> Result<Self, String> {
        let mut kept: Vec<(String, String)> = Vec::new();
        for (name, value) in list {
            if host_owns_variable(&platform_variable_name(name)) {
                if for_the_host.contains(name) {
                    continue;
                }
                return Err(format!(
                    "{HOST_WOULD_DROP} {name}, which the host owns, so no session of it would \
                     have the variable"
                ));
            }
            if !asks_for(name) {
                return Err(format!(
                    "{NOT_READ_WHOLE} the variable {name} has a name the check cannot ask the \
                     shell for (letters, digits and underscores, at most {NAME_CHARACTERS})"
                ));
            }
            // The worker holds a name once, the last value given.
            kept.retain(|(held, _)| held != name);
            kept.push((name.clone(), value.clone()));
        }
        kept.sort();
        if !kept.iter().any(|(name, _)| name == marker.0) {
            return Err(format!(
                "{NOT_AS_GIVEN} the run's marker {} is not in the list the harness gives the \
                 session",
                marker.0
            ));
        }
        Ok(Self {
            marker_name: marker.0.to_owned(),
            marker: marker.1.to_owned(),
            kept,
            cleared: cleared.to_vec(),
            allowed: allowed.to_vec(),
        })
    }

    /// The names the check asks the shell for, in the order of its parts.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.kept.iter().map(|(name, _)| name.as_str()).collect()
    }

    /// How many typed lines ask for the digests.
    #[must_use]
    pub fn value_parts(&self) -> usize {
        self.kept.len().div_ceil(PART_NAMES)
    }

    /// The names asked for by part `part`.
    fn part(&self, part: usize) -> &[(String, String)] {
        let start = (part * PART_NAMES).min(self.kept.len());
        let end = (start + PART_NAMES).min(self.kept.len());
        &self.kept[start..end]
    }

    /// The line to type for the digests of part `part`, whose end row carries `tag`. The line holds
    /// names and the digest program, and no value.
    ///
    /// Before any value is expanded it refuses a shell that has a variable of the line's own names,
    /// a function named `builtin` or for the digest program's executables, an alias named `builtin`,
    /// for a word of the line or for those executables, a global alias, or a `DEBUG`, `ZERR` or `ERR`
    /// trap, and says what it found ([`SHELL_REFUSED`]); no command is run before those tests are
    /// done, but for the trap builtin's list once none of the others was found. Otherwise it calls
    /// the shell's builtins by their explicit form, so that a function or an alias named `printf`
    /// or `print` is not called with a value, turns tracing and echo off before any value is
    /// expanded, and, in an `always` block, sets back the options that were on and unsets its own
    /// variables, also where it stops part way. Its assignments are all in the block that the
    /// `always` block follows.
    ///
    /// An alias named for a word of the line takes effect when the shell reads the line, before any
    /// test is run: the lines refuse what the shell has and cannot show a state that changed them.
    #[must_use]
    pub fn value_line(&self, part: usize, tag: usize) -> String {
        let names: Vec<&str> = self
            .part(part)
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        let template = r#"if [[ @EXISTS@ ]]; then print -r -- "@ROW@ refused variable:krenv"; print -r -- "@ROW@ end @TAG@"; else { @CHECKS@if [[ -n ${krenv_r// /} ]]; then print -r -- "@ROW@ refused$krenv_r"; print -r -- "@ROW@ end @TAG@"; else krenv_t=; [[ -o xtrace ]] && krenv_t=x; [[ -o verbose ]] && krenv_t=${krenv_t}v; builtin unsetopt xtrace verbose; for krenv_n in @NAMES@; do if [[ ${parameters[$krenv_n]} == *'export'* ]]; then krenv_d=$(builtin printf '%s\0%s\0%s' "${@MARKER@}" "$krenv_n" "${(P)krenv_n}" | @PROGRAM@); builtin print -r -- "@ROW@ value $krenv_n ${krenv_d[1,@DIGITS@]}"; else builtin print -r -- "@ROW@ value $krenv_n missing"; fi; done; builtin print -r -- "@ROW@ end @TAG@"; fi; } always { [[ ${krenv_t-} == *'x'* ]] && builtin setopt xtrace; [[ ${krenv_t-} == *'v'* ]] && builtin setopt verbose; builtin unset krenv_d krenv_n krenv_t krenv_r; }; fi"#;
        template
            .replace("@EXISTS@", &own_variable_exists())
            .replace("@CHECKS@", &refusal_checks())
            .replace("@NAMES@", &names.join(" "))
            .replace("@MARKER@", &self.marker_name)
            .replace("@PROGRAM@", digest_program())
            .replace("@DIGITS@", &DIGEST_CHARACTERS.to_string())
            .replace("@ROW@", ROW)
            .replace("@TAG@", &tag.to_string())
    }

    /// The line to type for the names the shell exports, from the one after `skipped` of its sorted
    /// list on, whose end row carries `tag`: each row carries the name's position in the shell's
    /// list, one row says how many names the shell exports, and one carries a digest of the whole
    /// sorted list, so that the parts are read as one snapshot ([`Snapshot`]); the list leaves out
    /// [`LINE_CAPABILITY`], which a line's own answer can give or not. It holds no value,
    /// refuses a shell in the states the value line refuses (`refusal_checks`), and unsets its own
    /// variables also where it stops part way.
    #[must_use]
    pub fn exported_line(skipped: usize, tag: usize) -> String {
        let (first, last) = (skipped + 1, skipped + PART_NAMES);
        let template = r#"if [[ @EXISTS@ ]]; then print -r -- "@ROW@ refused variable:krenv"; print -r -- "@ROW@ end @TAG@"; else { @CHECKS@if [[ -n ${krenv_r// /} ]]; then print -r -- "@ROW@ refused$krenv_r"; print -r -- "@ROW@ end @TAG@"; else krenv_e=(${(@)${(@ko)parameters[(R)*export*]}:#@CAPABILITY@}); krenv_i=@SKIPPED@; for krenv_n in ${krenv_e[@FIRST@,@LAST@]}; do krenv_i=$((krenv_i+1)); builtin print -r -- "@ROW@ exported $krenv_i $krenv_n"; done; builtin print -r -- "@ROW@ total ${#krenv_e}"; krenv_d=$(builtin print -rl -- "${(@)krenv_e}" | @PROGRAM@); builtin print -r -- "@ROW@ snapshot ${krenv_d[1,@DIGITS@]}"; builtin print -r -- "@ROW@ end @TAG@"; fi; } always { builtin unset krenv_e krenv_i krenv_n krenv_d krenv_r; }; fi"#;
        template
            .replace("@EXISTS@", &own_variable_exists())
            .replace("@CHECKS@", &refusal_checks())
            .replace("@CAPABILITY@", LINE_CAPABILITY)
            .replace("@SKIPPED@", &skipped.to_string())
            .replace("@FIRST@", &first.to_string())
            .replace("@LAST@", &last.to_string())
            .replace("@PROGRAM@", digest_program())
            .replace("@DIGITS@", &DIGEST_CHARACTERS.to_string())
            .replace("@ROW@", ROW)
            .replace("@TAG@", &tag.to_string())
    }

    /// The line a pass prints, so that a log shows the check ran and what it compared: the names
    /// compared, `ok`, how many exported names were read ([`LINE_CAPABILITY`] is not among them,
    /// so a pass no longer shows whether the reads had it), and the exported names that were not
    /// compared, which only the entry's cleared patterns judge. Never a value and never a digest.
    #[must_use]
    pub fn passed_line(&self, exported: &[String]) -> String {
        let others: Vec<&str> = exported
            .iter()
            .map(String::as_str)
            .filter(|name| !self.kept.iter().any(|(kept, _)| kept == name))
            .collect();
        format!(
            "{PASSED} ok: {} ({} names compared, {} exported names read; not compared, and judged \
             only by the entry's cleared patterns: {})",
            self.names().join(", "),
            self.kept.len(),
            exported.len(),
            if others.is_empty() {
                "none".to_owned()
            } else {
                others.join(", ")
            }
        )
    }

    /// The name of a variable whose value the screen's `rows` show, where one does: no line the
    /// check types holds a value and no shell prints one, so a row that shows one is a leak. A
    /// value shorter than [`SHORTEST_VALUE_CHECKED`] characters is not looked for: it would be found
    /// in the screen's own words.
    #[must_use]
    pub fn shown_on(&self, rows: &[String]) -> Option<&str> {
        self.kept
            .iter()
            .filter(|(_, value)| value.chars().count() >= SHORTEST_VALUE_CHECKED)
            .find(|(_, value)| rows.iter().any(|row| row.contains(value.as_str())))
            .map(|(name, _)| name.as_str())
    }

    /// What part `part` of the answer says, read from the `rows` of the screen once the row that
    /// ends it, numbered `tag`, shows.
    ///
    /// # Errors
    ///
    /// Returns why the answer is not whole: no end row, a name asked for with no row, or a name
    /// with two.
    pub fn read_values(
        &self,
        part: usize,
        tag: usize,
        rows: &[String],
    ) -> Result<Vec<(String, Reading)>, String> {
        let answer = rows_before_the_end(rows, tag)?;
        refused_by_the_shell(&answer)?;
        let mut readings = Vec::new();
        for (name, _) in self.part(part) {
            let mut said = answer.iter().filter_map(|row| match row {
                Row::Value(named, reading) if named == name => Some(reading.clone()),
                _ => None,
            });
            match (said.next(), said.next()) {
                (Some(reading), None) => readings.push((name.clone(), reading)),
                (None, _) => {
                    return Err(format!(
                        "{NOT_READ_WHOLE} the screen shows the end of part {part} and no row for \
                         {name}, so the answer was cut"
                    ));
                }
                (Some(_), Some(_)) => {
                    return Err(format!(
                        "{NOT_READ_WHOLE} the screen shows two rows for {name}"
                    ));
                }
            }
        }
        Ok(readings)
    }

    /// Judges the whole answer: the `readings` of every name asked for and the names `exported`
    /// by the shell, as many as it said it exports.
    ///
    /// # Errors
    ///
    /// Returns why, naming each variable that differs, is missing, or is exported though the
    /// build list forbids it, and never a value.
    pub fn judge(&self, readings: &[(String, Reading)], exported: &[String]) -> Result<(), String> {
        let reading_of = |name: &str| {
            readings
                .iter()
                .find(|(named, _)| named == name)
                .map(|(_, reading)| reading)
        };
        let given = |name: &str, value: &str| Reading::Digest(digest(&self.marker, name, value));
        // The marker is in every digest: a shell whose marker is not the run's has no digest of
        // any other name that can be trusted either way.
        let marker_given = self
            .kept
            .iter()
            .find(|(name, _)| *name == self.marker_name)
            .map(|(name, value)| given(name, value));
        if reading_of(&self.marker_name) != marker_given.as_ref() {
            return Err(format!(
                "{NOT_AS_GIVEN} the run's marker {} is not in the shell as the harness gave it, \
                 so no other name was compared",
                self.marker_name
            ));
        }
        if !exported.contains(&self.marker_name) {
            return Err(format!(
                "{NOT_READ_WHOLE} the names the shell exports do not hold {}",
                self.marker_name
            ));
        }
        let mut differs = Vec::new();
        let mut missing = Vec::new();
        for (name, value) in &self.kept {
            match reading_of(name) {
                Some(Reading::Digest(shown)) if *shown == digest(&self.marker, name, value) => {}
                Some(Reading::Digest(_)) => differs.push(name.as_str()),
                Some(Reading::Missing) | None => missing.push(name.as_str()),
            }
        }
        let forbidden: Vec<&str> = exported
            .iter()
            .map(String::as_str)
            .filter(|name| !self.allowed.iter().any(|allowed| allowed == name))
            .filter(|name| keys::cleared(&self.cleared, name))
            .collect();
        let mut why = Vec::new();
        if !differs.is_empty() {
            why.push(format!(
                "the shell's value is not the one given for {}",
                differs.join(", ")
            ));
        }
        if !missing.is_empty() {
            why.push(format!(
                "the shell does not export {}, which was given",
                missing.join(", ")
            ));
        }
        if !forbidden.is_empty() {
            why.push(format!(
                "the shell exports {}, which the build list clears",
                forbidden.join(", ")
            ));
        }
        if why.is_empty() {
            Ok(())
        } else {
            Err(format!("{NOT_AS_GIVEN} {}", why.join("; ")))
        }
    }
}

/// What the screen's rows say of the names the shell exports: the names this part lists, and how
/// many names the shell exports in all, [`LINE_CAPABILITY`] not counted. `read` are the names the
/// earlier parts listed, and `said` is the total those parts gave, where there were any.
///
/// A part is whole only when it lists exactly the names it was asked for: the ones from position
/// `read.len() + 1` on, at most [`PART_NAMES`] and no fewer than the total leaves, each with the
/// position the shell gave it, no name twice, and the same total as every part before it.
///
/// # Errors
///
/// Returns why the answer is not whole: no end row numbered `tag`, no count or two, a total that
/// changed, a row as wide as the screen (which a longer name would wrap), a part that lists more
/// or fewer names than it was asked for, a name out of its position, or a name twice.
pub fn read_exported(
    tag: usize,
    read: &[String],
    said: Option<&Snapshot>,
    rows: &[String],
) -> Result<(Vec<String>, Snapshot), String> {
    let answer = rows_before_the_end(rows, tag)?;
    refused_by_the_shell(&answer)?;
    let mut listed = Vec::new();
    let mut total = None;
    let mut digests = Vec::new();
    for row in &answer {
        match row {
            Row::Exported(position, name) => listed.push((*position, *name)),
            Row::Snapshot(digest) => digests.push(*digest),
            Row::Total(count) => {
                let earlier = total.replace(*count);
                if earlier.is_some() {
                    return Err(format!(
                        "{NOT_READ_WHOLE} the screen shows two counts of the names the shell \
                         exports"
                    ));
                }
            }
            _ => {}
        }
    }
    let Some(total) = total else {
        return Err(format!(
            "{NOT_READ_WHOLE} the screen shows the end of the answer and not how many names the \
             shell exports"
        ));
    };
    let digest = match digests.as_slice() {
        [digest]
            if digest.len() == DIGEST_CHARACTERS
                && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
        {
            (*digest).to_owned()
        }
        _ => {
            return Err(format!(
                "{NOT_READ_WHOLE} the screen shows no one digest of the whole list of exported \
                 names"
            ));
        }
    };
    if let Some(said) = said.filter(|said| said.total != total) {
        return Err(format!(
            "{NOT_READ_WHOLE} the shell said it exports {} names and then {total}, not counting \
             the capability of its line",
            said.total
        ));
    }
    if said.is_some_and(|said| said.digest != digest) {
        return Err(format!(
            "{NOT_READ_WHOLE} the shell's list of exported names is not the same in every part: \
             it changed while the parts were read"
        ));
    }
    let columns = usize::from(kr_e2e_m1b::window::COLUMNS);
    if rows
        .iter()
        .any(|row| row.trim_end().starts_with(ROW) && row.trim_end().chars().count() >= columns)
    {
        return Err(format!(
            "{NOT_READ_WHOLE} a name the shell exports is as wide as the screen, which wraps it"
        ));
    }
    let asked = PART_NAMES.min(total.saturating_sub(read.len()));
    if listed.len() != asked {
        return Err(format!(
            "{NOT_READ_WHOLE} a part asked for {asked} names from position {} and the screen \
             shows {}",
            read.len() + 1,
            listed.len()
        ));
    }
    let mut names: Vec<String> = Vec::with_capacity(asked);
    for (offset, (position, name)) in listed.into_iter().enumerate() {
        if position != read.len() + offset + 1 {
            return Err(format!(
                "{NOT_READ_WHOLE} {name} shows at position {position} where the part's \
                 position {} should be",
                read.len() + offset + 1
            ));
        }
        if read.iter().chain(&names).any(|earlier| earlier == name) {
            return Err(format!("{NOT_READ_WHOLE} {name} is listed twice"));
        }
        names.push(name.to_owned());
    }
    Ok((names, Snapshot { total, digest }))
}

/// The rows of one answer, before the row that ends it.
enum Row<'a> {
    Value(&'a str, Reading),
    Exported(usize, &'a str),
    Total(usize),
    /// The digest of the whole sorted list of exported names, as the shell has it.
    Snapshot(&'a str),
    /// What the shell has that the line refuses to go on with, in the line's words.
    Refused(Vec<&'a str>),
}

/// Fails where the shell's answer is a refusal: the line asked for no value, and says what the
/// shell has, by name and never a value.
fn refused_by_the_shell(answer: &[Row<'_>]) -> Result<(), String> {
    for row in answer {
        if let Row::Refused(found) = row {
            return Err(format!(
                "{SHELL_REFUSED} it has {}, so no value was expanded and nothing was compared",
                found.join(" ")
            ));
        }
    }
    Ok(())
}

/// Reads the rows that are answer rows and that come before the row `KRENV end <tag>`.
fn rows_before_the_end(rows: &[String], tag: usize) -> Result<Vec<Row<'_>>, String> {
    let mut answer = Vec::new();
    for row in rows {
        let words: Vec<&str> = row.split_whitespace().collect();
        match words.as_slice() {
            [first, "end", number] if *first == ROW && *number == tag.to_string() => {
                return Ok(answer);
            }
            [first, "value", name, said] if *first == ROW && asks_for(name) => {
                if *said == "missing" {
                    answer.push(Row::Value(name, Reading::Missing));
                } else if said.len() == DIGEST_CHARACTERS
                    && said.bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    answer.push(Row::Value(name, Reading::Digest((*said).to_owned())));
                }
            }
            [first, "exported", position, name] if *first == ROW => {
                if let Ok(position) = position.parse() {
                    answer.push(Row::Exported(position, name));
                }
            }
            [first, REFUSED, found @ ..]
                if *first == ROW
                    && !found.is_empty()
                    && found.iter().all(|word| is_a_refusal_word(word)) =>
            {
                answer.push(Row::Refused(found.to_vec()))
            }
            [first, "snapshot", digest] if *first == ROW => answer.push(Row::Snapshot(digest)),
            [first, "total", count] if *first == ROW => {
                if let Ok(count) = count.parse() {
                    answer.push(Row::Total(count));
                }
            }
            _ => {}
        }
    }
    Err(format!(
        "{NOT_READ_WHOLE} the screen does not show the end row of the answer (number {tag})"
    ))
}

/// Whether the check can ask the shell for `name`: it is typed unquoted and read back as one row.
fn asks_for(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_CHARACTERS
        && !name.starts_with(|character: char| character.is_ascii_digit())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARKER: &str = "E2E_RUN_MARK";

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn texts(list: &[&str]) -> Vec<String> {
        list.iter().map(|text| (*text).to_owned()).collect()
    }

    fn the_list() -> Vec<(String, String)> {
        pairs(&[
            (MARKER, "run-1"),
            ("HOME", "/run/h"),
            ("CODEX_HOME", "/run/agent-config"),
            ("PROVIDER_LOGIN", "not-a-real-login"),
            ("KR_STATE_DIR", "/run/s"),
            ("TERM", "xterm-256color"),
        ])
    }

    fn expected(cleared: &[&str], allowed: &[&str]) -> Expected {
        Expected::new(
            &the_list(),
            (MARKER, "run-1"),
            &texts(&["KR_STATE_DIR", "TERM"]),
            &texts(cleared),
            &texts(allowed),
        )
        .expect("an expectation")
    }

    /// The rows a shell that holds exactly `held` writes for every part, and the names it exports.
    fn answer_of(held: &[(&str, &str)], expected: &Expected) -> Answer {
        let held = pairs(held);
        let mut readings = Vec::new();
        for (name, _) in &expected.kept {
            readings.push((
                name.clone(),
                held.iter()
                    .find(|(held, _)| held == name)
                    .map_or(Reading::Missing, |(_, value)| {
                        Reading::Digest(digest("run-1", name, value))
                    }),
            ));
        }
        Answer {
            readings,
            exported: held.iter().map(|(name, _)| name.clone()).collect(),
        }
    }

    struct Answer {
        readings: Vec<(String, Reading)>,
        exported: Vec<String>,
    }

    fn the_run_shell() -> Vec<(&'static str, &'static str)> {
        vec![
            (MARKER, "run-1"),
            ("HOME", "/run/h"),
            ("CODEX_HOME", "/run/agent-config"),
            ("PROVIDER_LOGIN", "not-a-real-login"),
            ("PATH", "/usr/bin"),
        ]
    }

    /// The digest of a fixed marker, name and value, as `printf '%s\0%s\0%s' abc123 HOME /tmp/x |
    /// shasum -a 256` prints it: the shell and the harness compute the same.
    #[test]
    fn the_digest_is_the_one_a_shell_computes_from_its_marker_name_and_value() {
        assert_eq!(digest("abc123", "HOME", "/tmp/x"), "d8d7f90cd10cd391");
        assert_ne!(
            digest("abc123", "HOME", "/tmp/x"),
            digest("other", "HOME", "/tmp/x")
        );
    }

    #[test]
    fn a_shell_that_holds_what_it_was_given_passes() {
        let expected = expected(&["*_LOGIN"], &["PROVIDER_LOGIN"]);
        let answer = answer_of(&the_run_shell(), &expected);
        assert_eq!(expected.judge(&answer.readings, &answer.exported), Ok(()));
    }

    #[test]
    fn a_value_that_differs_is_refused_by_its_name_and_never_shows_either_value() {
        let expected = expected(&[], &[]);
        let mut shell = the_run_shell();
        shell[3] = ("PROVIDER_LOGIN", "another-login");
        let answer = answer_of(&shell, &expected);
        let why = expected
            .judge(&answer.readings, &answer.exported)
            .expect_err("a changed value is refused");
        assert!(why.contains("PROVIDER_LOGIN"), "{why}");
        assert!(
            !why.contains("another-login") && !why.contains("not-a-real-login"),
            "{why}"
        );
        assert!(!why.contains("HOME,") && !why.contains(" HOME"), "{why}");
    }

    #[test]
    fn a_name_the_shell_does_not_export_is_refused_by_its_name() {
        let expected = expected(&[], &[]);
        let mut shell = the_run_shell();
        shell.retain(|(name, _)| *name != "CODEX_HOME");
        let answer = answer_of(&shell, &expected);
        let why = expected
            .judge(&answer.readings, &answer.exported)
            .expect_err("a missing name is refused");
        assert!(
            why.contains("CODEX_HOME") && why.contains("does not export"),
            "{why}"
        );
    }

    #[test]
    fn an_exported_name_the_build_list_clears_is_refused_unless_the_list_sets_it_itself() {
        let expected = expected(&["*_API_KEY", "PROVIDER_*"], &["PROVIDER_LOGIN"]);
        let mut shell = the_run_shell();
        shell.push(("OPENAI_API_KEY", "not-a-real-key"));
        let answer = answer_of(&shell, &expected);
        let why = expected
            .judge(&answer.readings, &answer.exported)
            .expect_err("a forbidden exported name is refused");
        assert!(
            why.contains("OPENAI_API_KEY") && why.contains("clears"),
            "{why}"
        );
        assert!(
            !why.contains("PROVIDER_LOGIN") && !why.contains("not-a-real-key"),
            "{why}"
        );
    }

    #[test]
    fn a_name_of_the_list_the_host_would_drop_is_refused_before_anything_is_typed() {
        let mut list = the_list();
        list.push(("KR_VARIANTS".to_owned(), "1".to_owned()));
        let why = Expected::new(
            &list,
            (MARKER, "run-1"),
            &texts(&["KR_STATE_DIR", "TERM"]),
            &[],
            &[],
        )
        .expect_err("a name the host drops is refused");
        assert!(
            why.contains("KR_VARIANTS") && why.contains("drops"),
            "{why}"
        );
        // The names the harness gives `kr` itself, and the host drops by design, are not asked for.
        assert!(!expected(&[], &[]).names().contains(&"KR_STATE_DIR"));
        assert!(!expected(&[], &[]).names().contains(&"TERM"));
    }

    #[test]
    fn a_list_without_the_runs_marker_or_with_a_name_the_check_cannot_ask_for_is_refused() {
        let list = pairs(&[("HOME", "/run/h")]);
        let why = Expected::new(&list, (MARKER, "run-1"), &[], &[], &[])
            .expect_err("no marker is refused");
        assert!(why.contains(MARKER), "{why}");
        let list = pairs(&[(MARKER, "run-1"), ("A B", "x")]);
        let why = Expected::new(&list, (MARKER, "run-1"), &[], &[], &[])
            .expect_err("a name with a space is refused");
        assert!(why.contains("A B"), "{why}");
    }

    #[test]
    fn a_marker_the_shell_does_not_hold_is_the_one_failure_and_no_other_name_is_compared() {
        let expected = expected(&[], &[]);
        let mut shell = the_run_shell();
        shell[0] = (MARKER, "another-run");
        let answer = answer_of(&shell, &expected);
        let why = expected
            .judge(&answer.readings, &answer.exported)
            .expect_err("a marker that differs is refused");
        assert!(
            why.contains(MARKER) && why.contains("no other name was compared"),
            "{why}"
        );
        assert!(!why.contains("HOME"), "{why}");
    }

    #[test]
    fn the_names_are_asked_for_in_parts_that_fit_the_screen_and_no_line_holds_a_value() {
        let many: Vec<(String, String)> = (0..25)
            .map(|index| (format!("NAME_{index:02}"), format!("secret-value-{index}")))
            .chain([(MARKER.to_owned(), "run-1".to_owned())])
            .collect();
        let expected =
            Expected::new(&many, (MARKER, "run-1"), &[], &[], &[]).expect("an expectation");
        assert_eq!(expected.value_parts(), 3);
        let mut asked = 0;
        for part in 0..expected.value_parts() {
            let line = expected.value_line(part, part);
            assert!(
                !line.contains("secret-value") && !line.contains("run-1"),
                "{line}"
            );
            assert!(!line.contains('\n') && !line.contains('\r'), "one line");
            asked += line.matches("NAME_").count() + line.matches(MARKER).count() - 1;
        }
        assert_eq!(asked, 26, "every name is asked for once");
        for part in 0..expected.value_parts() {
            assert!(expected.part(part).len() <= PART_NAMES);
        }
    }

    #[test]
    fn an_answer_whose_rows_were_cut_is_refused_and_not_taken_for_a_missing_name() {
        let expected = expected(&[], &[]);
        let names = expected.names();
        let whole: Vec<String> = names
            .iter()
            .map(|name| format!("{ROW} value {name} {}", "0".repeat(DIGEST_CHARACTERS)))
            .chain([format!("{ROW} end 7")])
            .collect();
        assert!(expected.read_values(0, 7, &whole).is_ok());
        // The first rows scrolled off the screen.
        let scrolled = &whole[2..];
        let why = expected
            .read_values(0, 7, scrolled)
            .expect_err("a scrolled answer is refused");
        assert!(why.contains("cut") && why.contains(names[0]), "{why}");
        // The line was still running when the screen was read: no end row.
        let early = &whole[..whole.len() - 1];
        let why = expected
            .read_values(0, 7, early)
            .expect_err("an answer without its end row is refused");
        assert!(why.contains("end row"), "{why}");
        // The end row of another part is not this part's.
        let other = [
            whole[..whole.len() - 1].to_vec(),
            vec![format!("{ROW} end 6")],
        ]
        .concat();
        assert!(expected.read_values(0, 7, &other).is_err());
        // The echo of the typed line is not an answer.
        let echo = vec![expected.value_line(0, 7)];
        assert!(expected.read_values(0, 7, &echo).is_err());
        // A cut list of the exported names.
        let exported = [
            format!("{ROW} exported 1 {MARKER}"),
            format!("{ROW} total 3"),
            format!("{ROW} snapshot {}", "0".repeat(DIGEST_CHARACTERS)),
        ];
        assert!(
            read_exported(7, &[], None, &exported).is_err(),
            "no end row"
        );
        let width = "N".repeat(usize::from(kr_e2e_m1b::window::COLUMNS) - ROW.len() - 12);
        let wide = [
            format!("{ROW} exported 1 {width}"),
            format!("{ROW} total 1"),
            format!("{ROW} snapshot {}", "0".repeat(DIGEST_CHARACTERS)),
            format!("{ROW} end 7"),
        ];
        assert!(
            read_exported(7, &[], None, &wide).is_err(),
            "a wrapped row is not a name"
        );
    }

    /// The names of the list the tests' shell exports.
    fn all_names() -> Vec<String> {
        (1..=12).map(|index| format!("NAME_{index:02}")).collect()
    }

    /// The rows of one part of the exported names: `names` from the position after `skipped`, the
    /// shell's `total`, the digest of its list of twelve names, and the end row `tag`.
    fn exported_part(skipped: usize, names: &[&str], total: usize, tag: usize) -> Vec<String> {
        exported_part_of(skipped, names, total, &snapshot_digest(&all_names()), tag)
    }

    /// [`exported_part`] with the digest of the list the shell had when it made the part.
    fn exported_part_of(
        skipped: usize,
        names: &[&str],
        total: usize,
        digest: &str,
        tag: usize,
    ) -> Vec<String> {
        names
            .iter()
            .enumerate()
            .map(|(offset, name)| format!("{ROW} exported {} {name}", skipped + offset + 1))
            .chain([
                format!("{ROW} total {total}"),
                format!("{ROW} snapshot {digest}"),
                format!("{ROW} end {tag}"),
            ])
            .collect()
    }

    #[test]
    fn the_names_the_shell_exports_are_read_whole_or_the_check_refuses() {
        let all = all_names();
        let snap = Snapshot {
            total: 12,
            digest: snapshot_digest(&all),
        };
        let first: Vec<&str> = all[..10].iter().map(String::as_str).collect();
        let rest: Vec<&str> = all[10..].iter().map(String::as_str).collect();
        // Twelve names in two parts: the first of ten, the last the rest.
        let (names, said) =
            read_exported(3, &[], None, &exported_part(0, &first, 12, 3)).expect("a whole part");
        assert_eq!((names.len(), &said), (10, &snap));
        let (more, said) = read_exported(4, &names, Some(&said), &exported_part(10, &rest, 12, 4))
            .expect("the last part is the rest");
        assert_eq!((more, &said), (all[10..].to_vec(), &snap));
        assert_eq!(checks_the_snapshot(&all, &said), Ok(()));
        // The first part loses its first name: nine names where ten were asked for.
        let lost = exported_part(0, &first[1..], 12, 3);
        let why = read_exported(3, &[], None, &lost).expect_err("a short part is refused");
        assert!(
            why.contains("asked for 10") && why.contains("shows 9"),
            "{why}"
        );
        // The first row scrolled away in the last part: one name where two were asked for.
        let scrolled = exported_part(10, &rest[1..], 12, 4);
        assert!(read_exported(4, &names, Some(&snap), &scrolled).is_err());
        // A part with a name more than it was asked for.
        let surplus = exported_part(
            0,
            &all[..11].iter().map(String::as_str).collect::<Vec<_>>(),
            12,
            3,
        );
        assert!(read_exported(3, &[], None, &surplus).is_err());
        // A part that is asked for nothing, because every name was read, and lists a name.
        let beyond = exported_part(12, &["NAME_13"], 12, 5);
        assert!(read_exported(5, &all, Some(&snap), &beyond).is_err());
        // The total changes between parts.
        let why = read_exported(4, &names, Some(&snap), &exported_part(10, &rest, 13, 4))
            .expect_err("a total that changed is refused");
        assert!(why.contains("12") && why.contains("13"), "{why}");
        // A part that lists a name an earlier part listed, or one twice.
        let again = exported_part(10, &[first[0], rest[1]], 12, 4);
        let why = read_exported(4, &names, Some(&snap), &again).expect_err("a repeated name");
        assert!(why.contains("twice"), "{why}");
        let twice = exported_part(0, &[first[0], first[0]], 2, 3);
        assert!(read_exported(3, &[], None, &twice).is_err());
        // Names out of the positions the shell gave them (the part starts too late or too early).
        let late = exported_part(1, &first[1..], 12, 3);
        assert!(read_exported(3, &[], None, &late).is_err());
        let early = exported_part(9, &rest, 12, 4);
        assert!(read_exported(4, &names, Some(&snap), &early).is_err());
        // Two counts of the names.
        let mut doubled = exported_part(0, &first, 12, 3);
        doubled.insert(doubled.len() - 1, format!("{ROW} total 12"));
        let why = read_exported(3, &[], None, &doubled).expect_err("two counts are refused");
        assert!(why.contains("two counts"), "{why}");
        // One name replaces another between the parts at the same total: name 3 is no longer
        // exported and a name that sorts last is, so the second part carries another digest.
        let mut swapped = all.clone();
        swapped[2] = "NAME_13".to_owned();
        swapped.sort();
        let other = snapshot_digest(&swapped);
        let second = exported_part_of(10, &["NAME_11", "NAME_12"], 12, &other, 4);
        let why = read_exported(4, &names, Some(&snap), &second)
            .expect_err("a list that changed between parts is refused");
        assert!(why.contains("not the same in every part"), "{why}");
        // The names read must give the digest: the parts agree with each other and not with them.
        let wrong = Snapshot {
            total: 12,
            digest: other,
        };
        assert!(checks_the_snapshot(&all, &wrong).is_err());
        assert!(checks_the_snapshot(&all[..11], &snap).is_err());
        // A part with no digest, and one with two, is not read.
        let mut none = exported_part(0, &first, 12, 3);
        none.retain(|row| !row.contains("snapshot"));
        assert!(read_exported(3, &[], None, &none).is_err());
        let mut two = exported_part(0, &first, 12, 3);
        two.insert(0, format!("{ROW} snapshot {}", snap.digest));
        assert!(read_exported(3, &[], None, &two).is_err());
    }

    /// The system's `zsh`, or why not.
    fn system_zsh() -> Option<&'static str> {
        let found = ["/bin/zsh", "/usr/bin/zsh"]
            .into_iter()
            .find(|path| std::path::Path::new(path).exists());
        assert!(
            found.is_some() || !cfg!(target_os = "macos"),
            "macOS has /bin/zsh, and this test runs the lines in it"
        );
        found
    }

    /// What `zsh -f` writes on its output and its error output when it runs `prelude`, then `line`
    /// through `eval` (so that the aliases and functions of the prelude are in effect when the line
    /// is read, as a shell's start-up files leave them), then `after`, each on lines of their own,
    /// with `environment` and nothing else.
    fn zsh_runs(
        zsh: &str,
        environment: &[(String, String)],
        prelude: &str,
        line: &str,
        after: &str,
    ) -> (String, String) {
        let output = std::process::Command::new(zsh)
            .args(["-f", "-c"])
            .arg(format!(
                "zmodload zsh/parameter; {prelude}\neval \"$1\"\n{after}"
            ))
            .arg("zsh")
            .arg(line)
            .env_clear()
            .envs(environment.iter().cloned())
            .output()
            .expect("zsh runs");
        (
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    /// An environment of more names than one part lists, so that the exported names are read in
    /// two parts, with `held` besides. The fillers sort after the capability's name, which
    /// therefore falls in the first part.
    fn environment_of_two_parts(held: &[&str]) -> Vec<(String, String)> {
        environment_of(PART_NAMES + 2, held)
    }

    /// A search path, `padding` further exported names and `held` besides, so that the exported
    /// names fill as many parts as the padding asks for.
    fn environment_of(padding: usize, held: &[&str]) -> Vec<(String, String)> {
        let mut environment = vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())];
        environment.extend((0..padding).map(|n| (format!("PADDING_{n:02}"), "1".to_owned())));
        environment.extend(held.iter().map(|name| ((*name).to_owned(), "1".to_owned())));
        environment
    }

    /// The names of `environment_of_two_parts` that none of `parts` lists: `PATH` and the fillers,
    /// which both shells of a capability case hold whatever else either holds.
    fn left_out_of(parts: &[&[String]]) -> Vec<String> {
        environment_of_two_parts(&[])
            .into_iter()
            .map(|(name, _)| name)
            .filter(|held| !parts.iter().any(|part| part.contains(held)))
            .collect()
    }

    /// A zsh the cases that run lines in a real shell can use: the system's, or where the host has
    /// none (the build host's image carries no `zsh`) the managed package's own, which the crate's
    /// resolver finds. Where there is neither, the case fails when the run requires the shell
    /// packages and skips otherwise.
    fn zsh_for_the_case(case: &str) -> Option<String> {
        if let Some(system) = system_zsh() {
            return Some(system.to_owned());
        }
        match kr_e2e_m1b::shells::managed_zsh() {
            Ok(shell) => Some(shell.executable.display().to_string()),
            Err(why) if kr_e2e_m1b::shells::required() => {
                panic!("the {case} case's managed shell: {why}")
            }
            Err(why) => {
                eprintln!("skipping: the {case} case: {why}");
                None
            }
        }
    }

    /// What the check reads of one part: its names and the snapshot it states.
    type PartRead = (Vec<String>, Snapshot);

    /// The first two parts of the answer to the line that types the exported names, the first
    /// from a shell that holds `first` and the second from one that holds `second`, each as the
    /// check reads them: the second part's reading says whether the two are one list.
    fn two_parts_from_shells(
        zsh: &str,
        first: &[&str],
        second: &[&str],
    ) -> (PartRead, Result<PartRead, String>) {
        let rows_of = |held: &[&str], skipped: usize, tag: usize| -> Vec<String> {
            zsh_runs(
                zsh,
                &environment_of_two_parts(held),
                "",
                &Expected::exported_line(skipped, tag),
                "",
            )
            .0
            .lines()
            .map(str::to_owned)
            .collect()
        };
        let (names, snapshot) = read_exported(0, &[], None, &rows_of(first, 0, 0))
            .expect("the first part of a whole answer");
        assert_eq!(
            names.len(),
            PART_NAMES,
            "the environment has more names than a part"
        );
        let next = read_exported(1, &names, Some(&snapshot), &rows_of(second, names.len(), 1));
        ((names, snapshot), next)
    }

    /// A line whose answer came late ran without the capability that the shell integration gives
    /// each line, and one whose answer came in time ran with it: a shell that exports the
    /// capability at one typed line and not at the next is still one list of names, whichever
    /// comes first, and the list does not hold the capability's name.
    #[test]
    fn a_shell_that_holds_the_line_capability_at_one_typed_line_and_not_at_the_next_is_one_list() {
        let Some(zsh) = zsh_for_the_case("line capability") else {
            return;
        };
        let zsh = zsh.as_str();
        let (with, without) = ([LINE_CAPABILITY], []);
        let ((names, first), next) = two_parts_from_shells(zsh, &with, &without);
        assert!(
            next.is_ok(),
            "a shell that gained no name but the capability is one list: {next:?}"
        );
        let Ok((more, second)) = next else {
            unreachable!("asserted above")
        };
        assert_eq!(
            first, second,
            "the same total and digest, with or without the capability"
        );
        assert!(
            !names
                .iter()
                .chain(&more)
                .any(|name| name == LINE_CAPABILITY)
        );
        let left_out = left_out_of(&[&names, &more]);
        assert!(
            left_out.is_empty(),
            "the list leaves out names that both shells hold: {left_out:?}"
        );
        let ((names, third), next) = two_parts_from_shells(zsh, &without, &with);
        assert!(next.is_ok(), "the same in the other order: {next:?}");
        let Ok((more, fourth)) = next else {
            unreachable!("asserted above")
        };
        assert_eq!(third, fourth);
        assert_eq!(first, third);
        assert!(
            !names
                .iter()
                .chain(&more)
                .any(|name| name == LINE_CAPABILITY)
        );
        let left_out = left_out_of(&[&names, &more]);
        assert!(
            left_out.is_empty(),
            "in the other order the list leaves out names that both shells hold: {left_out:?}"
        );
    }

    /// The control: a name other than the capability that one answer holds and the next does not
    /// is a list that changed, and the reading says so, whichever name it is: also one that begins
    /// or ends as the capability's name does.
    #[test]
    fn a_shell_that_holds_another_name_at_one_typed_line_and_not_at_the_next_is_refused() {
        let Some(zsh) = zsh_for_the_case("control") else {
            return;
        };
        let zsh = zsh.as_str();
        for other in [
            "KR_SESSION",
            "KR_DETACH_TOKEN_ALSO",
            "OLD_KR_DETACH_TOKEN",
            "E2E_RUN_MARK",
        ] {
            let (_, next) = two_parts_from_shells(zsh, &[other], &[]);
            let failure =
                next.expect_err(&format!("a list that gained or lost {other} is refused"));
            assert!(
                failure.starts_with(NOT_READ_WHOLE) && failure.contains("names and then"),
                "{other}: {failure}"
            );
        }
    }

    /// The capability's name begins as the product's own names do, and no cleared pattern names
    /// one of those ([`keys::names`]): so the forbidden-name check judged nothing about it before
    /// it was left out of the list, and loses nothing now.
    #[test]
    fn the_line_capability_is_a_name_of_the_products_own_that_no_pattern_clears() {
        assert!(
            LINE_CAPABILITY.starts_with(keys::PRODUCT),
            "{LINE_CAPABILITY} does not begin with {}, so a pattern could clear it",
            keys::PRODUCT
        );
    }

    #[test]
    fn a_shell_in_a_state_the_line_refuses_is_refused_by_what_it_has_and_no_value_is_expanded() {
        let Some(zsh) = zsh_for_the_case("refused state") else {
            return;
        };
        let zsh = zsh.as_str();
        let expected = expected(&[], &[]);
        let list = the_list();
        let given: Vec<(String, String)> = list
            .iter()
            .filter(|(name, _)| !host_owns_variable(name))
            .cloned()
            .chain([("PATH".to_owned(), "/usr/bin:/bin".to_owned())])
            .collect();
        let line = expected.value_line(0, 0);
        let [env, shasum] = digest_executables();
        for (prelude, found) in [
            ("function builtin { \"$@\"; }", "function:builtin"),
            ("alias builtin=echo", "alias:builtin"),
            // A function named `builtin` that is called in a command substitution says so, and the
            // line must refuse before any is run.
            (
                "function builtin { print -r -- \"BUILTIN-CALLED-IN-SUBSHELL-$ZSH_SUBSHELL\" >&2; }",
                "function:builtin",
            ),
            (&format!("alias {env}=cat"), &format!("alias:{env}")),
            (&format!("alias {shasum}=cat"), &format!("alias:{shasum}")),
            ("alias then='then print ALIAS-RAN;'", "alias:then"),
            ("alias do='do print ALIAS-RAN;'", "alias:do"),
            ("alias print='builtin print'", "alias:print"),
            ("alias unset='builtin unset'", "alias:unset"),
            ("alias '{'='{ :;'", "alias:{"),
            ("TRAPERR() { :; }", "trap:ERR"),
            // A global alias named for a literal word of a test does not change the test.
            ("alias -g 0=1", "global-alias:0"),
            ("TRAPDEBUG() { :; }; alias -g 1=2", "trap:DEBUG"),
            ("krenv_t=1; alias -g 1=2", "variable:krenv"),
            ("krenv_t=1; alias -g '*1*'='*2*'", "variable:krenv"),
            (
                &format!("function {env} {{ cat; }}"),
                &format!("function:{env}"),
            ),
            (
                &format!("function {shasum} {{ cat; }}"),
                &format!("function:{shasum}"),
            ),
            ("alias -g xx=yy", "global-alias:xx"),
            ("trap : DEBUG", "trap:DEBUG"),
            ("trap : ZERR", "trap:ZERR"),
            ("TRAPDEBUG() { :; }", "trap:DEBUG"),
            ("krenv_t=1", "variable:krenv"),
            ("krenv_n=keep", "variable:krenv"),
            ("typeset -r krenv_n", "variable:krenv"),
        ] {
            let (shown, error) = zsh_runs(zsh, &given, prelude, &line, "");
            let rows: Vec<String> = shown.lines().map(str::to_owned).collect();
            let why = expected
                .read_values(0, 0, &rows)
                .expect_err(&format!("{prelude}: the shell is refused"));
            assert!(
                why.starts_with(SHELL_REFUSED) && why.contains(found),
                "{prelude}: {why}"
            );
            assert!(
                !error.contains("BUILTIN-CALLED-IN-SUBSHELL-1"),
                "{prelude}: a command substitution ran before the tests for `builtin` were done"
            );
            for (name, value) in &given {
                assert!(
                    value.len() < SHORTEST_VALUE_CHECKED
                        || !(shown.contains(value.as_str()) || error.contains(value.as_str())),
                    "{prelude}: the value of {name} was shown"
                );
            }
            // The line for the exported names refuses the same states, and shows no value either.
            let (shown, error) = zsh_runs(zsh, &given, prelude, &Expected::exported_line(0, 0), "");
            let rows: Vec<String> = shown.lines().map(str::to_owned).collect();
            let why = read_exported(0, &[], None, &rows).expect_err(&format!(
                "{prelude}: the shell is refused for its exported names"
            ));
            assert!(
                why.starts_with(SHELL_REFUSED) && why.contains(found),
                "{prelude}: {why}"
            );
            assert!(
                !error.contains("BUILTIN-CALLED-IN-SUBSHELL-1"),
                "{prelude}: a command substitution ran before the tests for `builtin` were done"
            );
            for (name, value) in &given {
                assert!(
                    value.len() < SHORTEST_VALUE_CHECKED
                        || !(shown.contains(value.as_str()) || error.contains(value.as_str())),
                    "{prelude}: the value of {name} was shown"
                );
            }
        }
        // A variable the shell had is neither overwritten nor deleted by a line that refuses.
        let (shown, _) = zsh_runs(
            zsh,
            &given,
            "krenv_n=keep",
            &line,
            "builtin print -r -- \"AFTER $krenv_n\"",
        );
        assert!(shown.contains("AFTER keep"), "{shown}");
        // The lines leave no variable of their own behind where they run to their end.
        let leftover = "(( ${+parameters[krenv_t]} + ${+parameters[krenv_d]} + ${+parameters[krenv_n]} \
             + ${+parameters[krenv_r]} + ${+parameters[krenv_e]} + ${+parameters[krenv_i]} )) \
             && builtin print -r -- LEFT-VARIABLE";
        for typed in [line.clone(), Expected::exported_line(0, 0)] {
            let (shown, error) = zsh_runs(zsh, &given, "", &typed, leftover);
            assert!(
                !shown.contains("LEFT-VARIABLE") && !error.contains("LEFT-VARIABLE"),
                "{shown}"
            );
        }
        // Where a line stops part way, its own variables are unset and the options that were on are
        // set back by the block that follows its try block, which runs whatever stops the try
        // block: that block holds the setting back and the unsetting, and the try block holds neither.
        // The line's assignments are all in the block that the `always` block follows.
        assert!(line.contains("; else { krenv_r=; "), "{line}");
        assert!(Expected::exported_line(0, 0).contains("; else { krenv_r=; "));
        let (_, after) = line.split_once("} always {").expect("an always block");
        let (tried, _) = line.split_once("} always {").expect("an always block");
        assert!(
            after.contains("builtin setopt xtrace") && !tried.contains("builtin setopt xtrace")
        );
        assert!(after.contains("builtin unset krenv_d krenv_n krenv_t krenv_r"));
        let names = Expected::exported_line(0, 0);
        let (tried, after) = names.split_once("} always {").expect("an always block");
        assert!(after.contains("builtin unset krenv_e krenv_i krenv_n krenv_d"));
        assert!(!tried.contains("builtin unset"));
        // And by a run: an error in the try block, here an assignment to a read-only variable after
        // the line's own variables are set, still has the next block set the options back and unset
        // the variables, and nothing after the error in the line runs.
        let stopped = "(( ${+parameters[krenv_t]} + ${+parameters[krenv_d]} + ${+parameters[krenv_n]} \
             + ${+parameters[krenv_r]} + ${+parameters[krenv_e]} + ${+parameters[krenv_i]} )) \
             && builtin print -r -- LEFT-VARIABLE; [[ -o verbose ]] && builtin print -r -- VERBOSE-IS-ON; \
             [[ -o xtrace ]] && builtin print -r -- XTRACE-IS-ON";
        for (typed, anchor) in [
            (line.clone(), "builtin print -r -- \"KRENV value"),
            (
                Expected::exported_line(0, 0),
                "builtin print -r -- \"KRENV exported",
            ),
        ] {
            let broken = typed.replacen(
                anchor,
                &format!("typeset -r krenv_stopped=1; krenv_stopped=2; {anchor}"),
                1,
            );
            assert_ne!(broken, typed, "the error is put into the try block");
            let (shown, error) = zsh_runs(zsh, &given, "setopt verbose xtrace", &broken, stopped);
            assert!(
                error.contains("read-only variable: krenv_stopped"),
                "the try block stopped: {error}"
            );
            assert!(
                !shown.contains(" end "),
                "nothing ran after the error: {shown}"
            );
            assert!(
                shown.contains("VERBOSE-IS-ON") && shown.contains("XTRACE-IS-ON"),
                "the options that were on are set back: {shown}"
            );
            assert!(
                !shown.contains("LEFT-VARIABLE"),
                "the variables are unset: {shown}"
            );
        }
    }

    /// A row that begins as a refusal but whose words are not of the kinds the line prints is not
    /// read as one: the echo of the typed line can wrap so that its text begins a row.
    #[test]
    fn a_row_that_begins_as_a_refusal_with_other_words_is_not_one() {
        let expected = expected(&[], &[]);
        for words in [
            "refused",
            "refused variable",
            "refused made-up:thing",
            "refused variable:",
        ] {
            let rows = vec![format!("{ROW} {words}"), format!("{ROW} end 0")];
            let why = expected
                .read_values(0, 0, &rows)
                .expect_err("an answer with no values is refused");
            assert!(!why.starts_with(SHELL_REFUSED), "{words}: {why}");
        }
        let rows = vec![
            format!("{ROW} refused variable:krenv alias:if"),
            format!("{ROW} end 0"),
        ];
        let why = expected.read_values(0, 0, &rows).expect_err("a refusal");
        assert!(why.starts_with(SHELL_REFUSED), "{why}");
    }

    #[test]
    fn a_pass_prints_the_names_it_compared_and_ok_and_no_value_and_no_digest() {
        let expected = expected(&[], &[]);
        let exported: Vec<String> = [
            "CODEX_HOME",
            "E2E_RUN_MARK",
            "HOME",
            "PROVIDER_LOGIN",
            "LANG",
            "LOGNAME",
            "SHLVL",
            "XDG_CONFIG_HOME",
        ]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
        let line = expected.passed_line(&exported);
        assert!(line.starts_with(PASSED), "{line}");
        assert!(line.contains(": ok: ") && !line.contains('\n'), "{line}");
        assert!(
            line.contains("(4 names compared, 8 exported names read; not compared"),
            "{line}"
        );
        // The exported names that were not compared are named, and the ones that were are not
        // named a second time as not compared.
        let (compared, not_compared) = line.split_once("not compared").expect("a statement");
        for name in ["LANG", "LOGNAME", "SHLVL", "XDG_CONFIG_HOME"] {
            assert!(not_compared.contains(name), "{name} is in {line}");
            assert!(!compared.contains(name), "{name} was compared: {line}");
        }
        assert!(
            !not_compared.contains("CODEX_HOME") && !not_compared.contains("PROVIDER_LOGIN"),
            "a name that was compared is not named as not compared: {line}"
        );
        assert!(
            expected.passed_line(&exported[..4]).ends_with(": none)"),
            "no name is left over where every exported name was compared"
        );
        for name in ["CODEX_HOME", "E2E_RUN_MARK", "HOME", "PROVIDER_LOGIN"] {
            assert!(line.contains(name), "{name} is in {line}");
        }
        for (name, value) in &the_list() {
            assert!(
                !line.contains(value.as_str()),
                "the value of {name} is in {line}"
            );
            assert!(
                !line.contains(&digest("run-1", name, value)),
                "the digest of {name} is in {line}"
            );
        }
    }

    #[test]
    fn a_row_that_shows_a_value_is_found_by_the_name_of_its_variable() {
        let expected = expected(&[], &[]);
        let quiet = vec![
            "kr-agents$ ".to_owned(),
            format!("{ROW} value HOME 0123456789abcdef"),
        ];
        assert_eq!(expected.shown_on(&quiet), None);
        let leaking = vec![format!("{ROW} value CODEX_HOME /run/agent-config")];
        assert_eq!(expected.shown_on(&leaking), Some("CODEX_HOME"));
    }

    /// The lines typed at the shell, run by a real `zsh` the way the managed shell runs them,
    /// answer as the harness computes. Needs `zsh`, which the run's own shell is.
    #[test]
    fn the_lines_a_zsh_runs_answer_as_the_harness_computes() {
        let Some(zsh) = zsh_for_the_case("typed lines") else {
            return;
        };
        let zsh = zsh.as_str();
        let list = the_list();
        let expected = Expected::new(
            &list,
            (MARKER, "run-1"),
            &texts(&["KR_STATE_DIR", "TERM"]),
            &texts(&["*_API_KEY"]),
            &[],
        )
        .expect("an expectation");
        // Runs the lines in a shell started with `prelude` typed first, as the session's start-up
        // text would be, and returns what the shell answered and everything it wrote to its screen
        // (its output and its error output, as one terminal shows both).
        let run_after = |prelude: &str, environment: &[(String, String)]| -> (Answer, String) {
            let shown = std::cell::RefCell::new(String::new());
            let ask = |line: &str| -> Vec<String> {
                let output = std::process::Command::new(zsh)
                    .args(["-f", "-c"])
                    .arg(format!("zmodload zsh/parameter; {prelude}\neval \"$1\""))
                    .arg("zsh")
                    .arg(line)
                    .env_clear()
                    .envs(environment.iter().cloned())
                    .output()
                    .expect("zsh runs");
                assert!(output.status.success(), "{output:?}");
                shown
                    .borrow_mut()
                    .push_str(&String::from_utf8_lossy(&output.stderr));
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .map(str::to_owned)
                    .collect()
            };
            let mut readings = Vec::new();
            for part in 0..expected.value_parts() {
                let rows = ask(&expected.value_line(part, part));
                readings.extend(
                    expected
                        .read_values(part, part, &rows)
                        .expect("a whole answer"),
                );
            }
            let mut exported = Vec::new();
            let mut said = None;
            loop {
                let rows = ask(&Expected::exported_line(exported.len(), 9));
                let (names, snapshot) =
                    read_exported(9, &exported, said.as_ref(), &rows).expect("a whole answer");
                exported.extend(names);
                if exported.len() == snapshot.total {
                    assert_eq!(checks_the_snapshot(&exported, &snapshot), Ok(()));
                    break;
                }
                said = Some(snapshot);
            }
            (Answer { readings, exported }, shown.into_inner())
        };
        let run = |environment: &[(String, String)]| run_after("", environment).0;
        let given: Vec<(String, String)> = list
            .iter()
            .filter(|(name, _)| !host_owns_variable(name))
            .cloned()
            .chain([("PATH".to_owned(), "/usr/bin:/bin".to_owned())])
            .collect();
        let pass = run(&given);
        assert_eq!(expected.judge(&pass.readings, &pass.exported), Ok(()));
        // A value that differs.
        let mut changed = given.clone();
        changed
            .iter_mut()
            .find(|(name, _)| name == "CODEX_HOME")
            .expect("held")
            .1 = "/elsewhere".to_owned();
        let answer = run(&changed);
        let why = expected
            .judge(&answer.readings, &answer.exported)
            .expect_err("a changed value is refused");
        assert!(
            why.contains("CODEX_HOME") && !why.contains("/elsewhere"),
            "{why}"
        );
        // A name that is not there.
        let mut lacking = given.clone();
        lacking.retain(|(name, _)| name != "PROVIDER_LOGIN");
        let answer = run(&lacking);
        let why = expected
            .judge(&answer.readings, &answer.exported)
            .expect_err("a missing name is refused");
        assert!(
            why.contains("PROVIDER_LOGIN") && why.contains("does not export"),
            "{why}"
        );
        // An exported name the build list clears.
        let mut forbidden = given.clone();
        forbidden.push(("GROQ_API_KEY".to_owned(), "not-a-real-key".to_owned()));
        let answer = run(&forbidden);
        let why = expected
            .judge(&answer.readings, &answer.exported)
            .expect_err("a cleared name is refused");
        assert!(
            why.contains("GROQ_API_KEY") && !why.contains("not-a-real-key"),
            "{why}"
        );
        // A shell whose start-up text defines functions named for the builtins the lines call and
        // turns tracing and echo on, and whose environment holds a name the digest program's
        // interpreter reads: the answer is the same, and no function is called, and nothing the
        // shell writes besides the answer holds a value.
        let prelude = "printf() { builtin print -r -- LEAK-PRINTF \"$@\" >&2; builtin printf \"$@\"; }; \
                       print() { builtin print -r -- LEAK-PRINT \"$@\" >&2; builtin print \"$@\"; }; \
                       unset() { builtin print -r -- LEAK-UNSET \"$@\" >&2; builtin unset \"$@\"; }; \
                       setopt xtrace verbose";
        let mut hostile = given.clone();
        hostile.push(("PERL5OPT".to_owned(), "-Mno::such::module".to_owned()));
        let (answer, shown) = run_after(prelude, &hostile);
        assert_eq!(expected.judge(&answer.readings, &answer.exported), Ok(()));
        for called in ["LEAK-PRINTF", "LEAK-PRINT", "LEAK-UNSET"] {
            assert!(!shown.contains(called), "{called} was called: {shown}");
        }
        for (name, value) in &given {
            assert!(
                value.len() < SHORTEST_VALUE_CHECKED || !shown.contains(value.as_str()),
                "the value of {name} is on the shell's screen"
            );
        }
        // The options the line turned off are set back where they were on, and left off where
        // they were off.
        let options_after = |before: &str| -> String {
            let output = std::process::Command::new(zsh)
                .args(["-f", "-c"])
                .arg(format!(
                    "zmodload zsh/parameter; {before}\n{}\n\
                     [[ -o xtrace ]] && builtin print -r -- XTRACE-ON; \
                     [[ -o verbose ]] && builtin print -r -- VERBOSE-ON; true",
                    expected.value_line(0, 0)
                ))
                .env_clear()
                .envs(given.iter().cloned())
                .output()
                .expect("zsh runs");
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        let on = options_after("setopt xtrace verbose");
        assert!(
            on.contains("XTRACE-ON") && on.contains("VERBOSE-ON"),
            "tracing and echo are set back on: {on}"
        );
        let off = options_after("");
        assert!(
            !off.contains("XTRACE-ON") && !off.contains("VERBOSE-ON"),
            "tracing and echo stay off: {off}"
        );
    }

    /// The exported names read the way the harness reads them: one typed line a part, each run by
    /// its own `zsh`, whose environment also holds the line's capability where
    /// `capability_in_part(part)` says so, as the shell holds it for a typed line the worker
    /// attributed in time. The capability is named here as the shell package names it, apart from
    /// [`LINE_CAPABILITY`]. The names, or why the answer was not read whole.
    fn exported_names_read_in_parts(
        zsh: &str,
        environment: &[(String, String)],
        capability_in_part: impl Fn(usize) -> bool,
    ) -> Result<Vec<String>, String> {
        let mut exported: Vec<String> = Vec::new();
        let mut said: Option<Snapshot> = None;
        for part in 0..40 {
            let mut held = environment.to_vec();
            if capability_in_part(part) {
                held.push(("KR_DETACH_TOKEN".to_owned(), "a-capability".to_owned()));
            }
            let (answer, _) = zsh_runs(
                zsh,
                &held,
                "",
                &Expected::exported_line(exported.len(), part),
                "",
            );
            let rows: Vec<String> = answer.lines().map(str::to_owned).collect();
            let (names, snapshot) = read_exported(part, &exported, said.as_ref(), &rows)?;
            exported.extend(names);
            if exported.len() == snapshot.total {
                checks_the_snapshot(&exported, &snapshot)?;
                return Ok(exported);
            }
            said = Some(snapshot);
        }
        Err("the names did not end in forty parts".to_owned())
    }

    /// The shell holds the line's capability for a typed line only when the worker attributed the
    /// line in time, and never at its prompt, so parts of one answer can differ by that one name,
    /// in any arrangement. The answer leaves it out, and is read whole whichever parts held it.
    #[test]
    fn the_exported_names_are_read_whole_whichever_parts_the_shell_held_the_line_capability_for() {
        let Some(zsh) = zsh_for_the_case("parts of the answer") else {
            return;
        };
        let zsh = zsh.as_str();
        let environment = environment_of(PART_NAMES * 3 + 2, &[]);
        let baseline = exported_names_read_in_parts(zsh, &environment, |_| false);
        assert!(baseline.is_ok(), "{baseline:?}");
        let baseline = baseline.unwrap_or_default();
        assert!(baseline.len() > 3 * PART_NAMES, "{} names", baseline.len());
        assert!(!baseline.iter().any(|name| name == LINE_CAPABILITY));
        // The first part held it and the later ones did not: the shell exported one name more in
        // the first part, and one fewer after.
        assert_eq!(
            exported_names_read_in_parts(zsh, &environment, |part| part == 0),
            Ok(baseline.clone()),
            "the first part held the capability"
        );
        // The first part did not and a later one did.
        assert_eq!(
            exported_names_read_in_parts(zsh, &environment, |part| part == 1),
            Ok(baseline.clone()),
            "the second part held the capability"
        );
        assert_eq!(
            exported_names_read_in_parts(zsh, &environment, |part| part % 2 == 1),
            Ok(baseline.clone()),
            "every other part held the capability"
        );
        // Every part held it.
        assert_eq!(
            exported_names_read_in_parts(zsh, &environment, |_| true),
            Ok(baseline),
            "every part held the capability"
        );
    }

    /// Only that one name is left out, by its exact name: a name that begins or ends with it, or
    /// shares its prefix, is read like any other.
    #[test]
    fn only_the_exact_name_of_the_line_capability_is_left_out_of_the_answer() {
        let Some(zsh) = zsh_for_the_case("near names") else {
            return;
        };
        let zsh = zsh.as_str();
        let near = [
            "KR_DETACH_TOKEN_2",
            "KR_DETACH",
            "XKR_DETACH_TOKEN",
            "KR_DETACH_TOKEN_",
        ];
        let environment = environment_of(12, &near);
        let names = exported_names_read_in_parts(zsh, &environment, |part| part == 0);
        assert!(names.is_ok(), "{names:?}");
        let names = names.unwrap_or_default();
        for name in near {
            assert!(names.iter().any(|read| read == name), "{name} is read");
        }
        assert!(!names.iter().any(|read| read == LINE_CAPABILITY));
    }

    /// The name the answer leaves out is the shell package's own name for the line's capability.
    #[test]
    fn the_name_left_out_is_the_one_the_shell_package_exports_for_a_line() {
        let source = include_str!("../../../../shells/zsh/src/kr_bridge_zle.c");
        assert!(
            source.contains(&format!(
                "#define KR_DETACH_TOKEN_VARIABLE \"{LINE_CAPABILITY}\""
            )),
            "the shell package names the line's capability {LINE_CAPABILITY}"
        );
    }
}
