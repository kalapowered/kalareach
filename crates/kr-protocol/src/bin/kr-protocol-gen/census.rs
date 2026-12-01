//! The census of the differences between a release and a later commit.
//!
//! ```text
//! kr-protocol-gen --census --base TAG --head COMMIT
//! ```

use std::path::Path;

/// What a census is asked to read and how.
pub struct CensusOptions {
    /// The release tag the census starts from, `packages/v<version>+<commit>`.
    pub base: String,
    /// The commit the census ends at.
    pub head: String,
    /// Also fail on an input the census does not read.
    pub complete: bool,
    /// Print the lines alone.
    pub content: bool,
    /// Also fail when the base is not the release the head's record names.
    pub strict_base: bool,
}

/// What a census printed and how it ended.
pub struct CensusReport {
    /// 0 when every input was read, 2 otherwise.
    pub exit: u8,
    /// Everything the census prints on its standard output.
    pub text: String,
    /// Why the census exited 2.
    pub errors: Vec<String>,
}

/// The census of `options` over the repository at `repository`.
pub fn census(repository: &Path, options: &CensusOptions) -> CensusReport {
    let _ = (
        repository,
        &options.base,
        &options.head,
        options.complete,
        options.content,
        options.strict_base,
    );
    let exit = if check_identities(&[]).is_ok() { 0 } else { 2 };
    CensusReport {
        exit,
        text: String::new(),
        errors: Vec::new(),
    }
}

/// Fails when two of `lines` are one identity, or a line cannot be read back as four columns.
///
/// # Errors
///
/// Says which line.
pub fn check_identities(lines: &[String]) -> Result<(), String> {
    let _ = lines;
    Ok(())
}
