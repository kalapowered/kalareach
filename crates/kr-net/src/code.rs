// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The pairing code: eight base58 characters. The first three are a public label, the other five
//! are known only to the machine and to whoever reads its screen.

use ring::rand::{SecureRandom, SystemRandom};

/// No `0`, `O`, `I` or `l`, which are easy to mix up.
const ALPHABET: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
const LEN: usize = 8;
const LABEL: usize = 3;

#[derive(Clone, PartialEq, Eq)]
pub struct Code(String);

impl Code {
    /// A fresh one.
    pub fn new() -> Code {
        let random = SystemRandom::new();
        let mut code = String::with_capacity(LEN);
        while code.len() < LEN {
            let mut byte = [0];
            random.fill(&mut byte).expect("the system has random numbers");
            // Only the bytes below a multiple of 58, so that every character is as likely.
            if byte[0] < 232 {
                code.push(ALPHABET[usize::from(byte[0]) % 58] as char);
            }
        }
        Code(code)
    }

    /// Whether the text is a link, as the QR code holds it: nobody typed it.
    pub fn is_link(text: &str) -> bool {
        let link = kr_brand::PAIR_LINK;
        text.trim().get(..link.len()).is_some_and(|start| start.eq_ignore_ascii_case(link))
    }

    /// What a person typed, pasted or scanned: with or without the link, with spaces or dashes.
    /// Characters that the alphabet leaves out are taken for the ones they look like.
    pub fn read(text: &str) -> Option<Code> {
        let mut text = text.trim();
        if Code::is_link(text) {
            text = text[kr_brand::PAIR_LINK.len()..].trim_start_matches('/');
        }
        let mut code = String::with_capacity(LEN);
        for c in text.chars() {
            let c = match c {
                c if c.is_whitespace() => continue,
                '-' | '_' | '\u{2010}'..='\u{2015}' | '\u{2212}' => continue,
                '0' | 'O' => 'o',
                'I' => 'i',
                'l' => 'L',
                c => c,
            };
            if code.len() == LEN || !c.is_ascii() || !ALPHABET.contains(&(c as u8)) {
                return None;
            }
            code.push(c);
        }
        (code.len() == LEN).then_some(Code(code))
    }

    /// The public part, under which the machine leaves its key on our server.
    pub fn label(&self) -> &str {
        &self.0[..LABEL]
    }

    /// The whole code, which is the password of the key exchange.
    pub(crate) fn secret(&self) -> &[u8] {
        self.0.as_bytes()
    }

    /// What the QR code holds. Only our app opens it, so the code never reaches a web page.
    pub fn link(&self) -> String {
        format!("{}{}", kr_brand::PAIR_LINK, self.0)
    }
}

impl Default for Code {
    fn default() -> Self {
        Code::new()
    }
}

/// "ABCD-EFGH", which is easier to copy by eye.
impl std::fmt::Display for Code {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "{}-{}", &self.0[..4], &self.0[4..])
    }
}

impl std::fmt::Debug for Code {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "Code({}...)", self.label())
    }
}

#[cfg(test)]
mod tests {
    use super::Code;

    #[test]
    fn a_code_reads_back_however_it_was_typed() {
        let code = Code::new();
        let shown = code.to_string();
        for typed in [shown.clone(), code.link(), shown.replace('-', " "), format!("  {shown}\n")] {
            assert_eq!(Code::read(&typed), Some(code.clone()), "{typed}");
        }
        assert_eq!(Code::read("KALAREACH:aaaa-bbbb"), Code::read("aaaabbbb"));
        assert_eq!(Code::read("0OIl-1111"), Code::read("ooiL1111"));
        for wrong in ["", "abc", "aaaabbbbc", "aaaa?bbb", "aaaa/bbb", "ααααββββ"] {
            assert_eq!(Code::read(wrong), None, "{wrong}");
        }
    }
}
