//! A launch's credential, in six forms that it could take in something that was written out.
//!
//! The launch keeps its private exchange in an owner-only file as 64 hexadecimal characters. A
//! case that looks for it in what the product prints, hands out or tells a client looks for the
//! text as it stands and for five other forms of the same 32 bytes: upper-case hexadecimal,
//! padded base64, unpadded base64url, the raw bytes and a list of their values in decimal. A form
//! not in that list (a split, a reversed or an encrypted copy) is not searched for.

use std::path::Path;

/// The credential of one launch, read from the file the launch wrote it to.
pub struct LaunchCredential {
    forms: Vec<(&'static str, Vec<u8>)>,
}

impl LaunchCredential {
    /// Reads the credential in `file`.
    ///
    /// # Panics
    ///
    /// Panics when the file does not hold 64 hexadecimal characters.
    pub fn read(file: &Path) -> Self {
        let text = std::fs::read_to_string(file).expect("the launch's credential file");
        Self::from_hexadecimal(&text)
    }

    /// The credential that `text` writes in 64 hexadecimal characters, around which white space
    /// is ignored.
    ///
    /// # Panics
    ///
    /// Panics when `text` is not 64 hexadecimal characters.
    pub fn from_hexadecimal(text: &str) -> Self {
        let text = text.trim();
        assert_eq!(text.len(), 64, "the credential is 32 bytes in hexadecimal");
        let bytes: Vec<u8> = (0..32)
            .map(|index| {
                u8::from_str_radix(&text[index * 2..index * 2 + 2], 16)
                    .expect("hexadecimal characters")
            })
            .collect();
        let url_safe = kr_protocol::scalars::to_base64url(&bytes);
        let mut standard = url_safe.replace('-', "+").replace('_', "/");
        while !standard.len().is_multiple_of(4) {
            standard.push('=');
        }
        Self {
            forms: vec![
                ("hexadecimal", text.to_ascii_lowercase().into_bytes()),
                (
                    "upper-case hexadecimal",
                    text.to_ascii_uppercase().into_bytes(),
                ),
                ("base64", standard.into_bytes()),
                ("base64url", url_safe.into_bytes()),
                ("raw bytes", bytes.clone()),
                ("a list of byte values", format!("{bytes:?}").into_bytes()),
            ],
        }
    }

    /// The name of the first form of the credential that `written` holds, or `None`.
    pub fn found_in(&self, written: &[u8]) -> Option<&'static str> {
        self.forms
            .iter()
            .find(|(_, form)| written.windows(form.len()).any(|window| window == form))
            .map(|(name, _)| *name)
    }

    /// Whether `written` holds `length` or more consecutive bytes of one form of the credential:
    /// a part of it, where `found_in` finds only a form whole. A text that no case may print
    /// holds no such part.
    ///
    /// # Panics
    ///
    /// Panics when `length` is 0.
    pub fn holds_part(&self, written: &[u8], length: usize) -> bool {
        self.forms.iter().any(|(_, form)| {
            form.windows(length)
                .any(|part| written.windows(length).any(|window| window == part))
        })
    }

    /// Each form of the credential, under its name.
    pub fn forms(&self) -> impl Iterator<Item = (&'static str, &[u8])> {
        self.forms
            .iter()
            .map(|(name, form)| (*name, form.as_slice()))
    }

    /// Each form of the credential planted in text of its own, which the search must find under
    /// that form's name: the control that shows a search that finds nothing is not a search that
    /// reads nothing.
    pub fn planted(&self) -> Vec<(&'static str, Vec<u8>)> {
        self.forms
            .iter()
            .map(|(name, form)| {
                let mut text = b"a line before, ".to_vec();
                text.extend_from_slice(form);
                text.extend_from_slice(b", and a line after");
                (*name, text)
            })
            .collect()
    }
}
