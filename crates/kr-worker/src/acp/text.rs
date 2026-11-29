//! The text rule: a prompt that an agent would run as a command of its own is refused.
//!
//! Both agents read a prompt that starts with `/` or `$` as one of their own commands, and some of
//! those install code or rewind work with no approval. Neither the person's view nor the worker
//! can tell which commands are harmless, so the rule is one line: after every white-space and
//! default-ignorable character is removed from the start of the text, a prompt that begins with a
//! prefix the connector's table lists is refused. The agents trim before they test, so the rule
//! removes at least what they remove.

/// The prefixes an agent reads as a command of its own. They are refused whatever list a
/// connector's table holds, which can only add to them.
const AGENT_COMMAND_PREFIXES: [&str; 2] = ["/", "$"];

/// The most bytes one prompt's text may have.
pub const MAX_PROMPT_BYTES: usize = 64 * 1024;

/// Why a prompt's text is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TextRefusal {
    /// The text starts with a prefix the agent reads as its own command.
    #[error(
        "ACP mode runs no agent commands, so a message that starts with / or $ is not sent; \
         use the agent in its terminal for them"
    )]
    AgentCommand,
    /// The text is longer than one prompt may be.
    #[error("a message to an agent in ACP mode is at most {MAX_PROMPT_BYTES} bytes")]
    TooLong,
}

/// Admits `text` as the text of a prompt, or says why not. `prefixes` adds to the two the module
/// always refuses; every entry is one character.
///
/// # Errors
///
/// Returns [`TextRefusal`] when the text is too long or begins with a listed prefix.
pub fn admit(text: &str, prefixes: &[String]) -> Result<(), TextRefusal> {
    if text.len() > MAX_PROMPT_BYTES {
        return Err(TextRefusal::TooLong);
    }
    let rest = text.trim_start_matches(|character: char| {
        character.is_whitespace() || is_default_ignorable(character)
    });
    if AGENT_COMMAND_PREFIXES
        .iter()
        .copied()
        .chain(prefixes.iter().map(String::as_str))
        .any(|prefix| rest.starts_with(prefix))
    {
        return Err(TextRefusal::AgentCommand);
    }
    Ok(())
}

/// Whether `character` has the Unicode property Default_Ignorable_Code_Point (Unicode 16).
const fn is_default_ignorable(character: char) -> bool {
    matches!(
        character as u32,
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF0..=0xFFF8
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE0FFF
    )
}
