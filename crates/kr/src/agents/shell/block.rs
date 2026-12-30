// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Whether what was typed so far leaves a loop, another block or a heredoc open: then the shell
//! waits for more, and the next line is the rest of it.

/// Words that open a block where a command can stand, and those that close one.
const OPENS: [&str; 11] = [
    "for", "foreach", "while", "until", "select", "if", "case", "switch", "function", "begin", "{",
];
const CLOSES: [&str; 5] = ["done", "fi", "esac", "end", "}"];
/// Behind these a command stands as at the start of a line.
const BEFORE: [&str; 6] = ["do", "then", "else", "elif", "!", "time"];

#[derive(Default)]
pub struct Block {
    depth: usize,
    /// The words that end the heredocs whose text comes next.
    heredocs: Vec<String>,
    /// The last line ends within quotes. Nobody means that, so it opens nothing.
    quoted: bool,
}

impl Block {
    pub fn read(&mut self, text: &str) {
        for line in text.lines() {
            match self.heredocs.first() {
                Some(end) if line.trim_start_matches('\t') == end => drop(self.heredocs.remove(0)),
                Some(_) => {}
                None => self.line(line),
            }
        }
    }

    pub fn open(&self) -> bool {
        self.depth > 0 || !self.heredocs.is_empty()
    }

    pub fn quoted(&self) -> bool {
        self.quoted
    }

    fn line(&mut self, line: &str) {
        let (words, quoted) = words(line);
        self.quoted = quoted;
        if quoted && !self.open() {
            return;
        }
        let braces = words.iter().any(|word| *word == Word::Plain("{".to_owned()));
        let mut command = true;
        for (at, word) in words.iter().enumerate() {
            let last = at + 1 == words.len();
            let word = match word {
                Word::Break(c) => {
                    // "list=(" and its end on a line of its own. A pattern of `case` has a bracket
                    // too, but never first.
                    if *c == '(' && last {
                        self.depth += 1;
                    } else if *c == ')' && at == 0 {
                        self.depth = self.depth.saturating_sub(1);
                    }
                    command = true;
                    continue;
                }
                Word::Heredoc(end) => {
                    self.heredocs.push(end.clone());
                    continue;
                }
                Word::Quoted => {
                    command = false;
                    continue;
                }
                Word::Plain(word) => word.as_str(),
            };
            // "function f {": the brace is what opens it.
            let by_brace = word == "function" && braces
                // "if (…) {", as PowerShell writes it.
                || word != "{" && words.get(at + 1) == Some(&Word::Break('('));
            if (command || word == "{" && last) && OPENS.contains(&word) && !by_brace {
                self.depth += 1;
                command = word == "{" || word == "if" || word == "while" || word == "until";
            } else if command && CLOSES.contains(&word) {
                self.depth = self.depth.saturating_sub(1);
            } else {
                command = command && BEFORE.contains(&word);
                if command && last && ["do", "then", "else"].contains(&word) {
                    // Also where the word that opened it wasn't seen, as in "if (cd x); then".
                    self.depth = self.depth.max(1);
                }
            }
        }
    }
}

#[derive(PartialEq)]
enum Word {
    Plain(String),
    /// A word with something in quotes, which is never one of the shell's own.
    Quoted,
    /// What ends a command, or begins one within another.
    Break(char),
    Heredoc(String),
}

/// The words of a line as a shell reads them, and whether it ends within quotes.
fn words(line: &str) -> (Vec<Word>, bool) {
    let mut words = Vec::new();
    let (mut word, mut plain) = (String::new(), true);
    let mut rest = line.chars().peekable();
    let end = |words: &mut Vec<Word>, word: &mut String, plain: &mut bool| {
        if !*plain {
            words.push(Word::Quoted);
        } else if !word.is_empty() {
            words.push(Word::Plain(std::mem::take(word)));
        }
        word.clear();
        *plain = true;
    };
    while let Some(c) = rest.next() {
        match c {
            '\\' => {
                rest.next();
                plain = false;
            }
            '\'' | '"' => {
                plain = false;
                loop {
                    match rest.next() {
                        None => return (words, true),
                        Some('\\') if c == '"' => drop(rest.next()),
                        Some(next) if next == c => break,
                        Some(_) => {}
                    }
                }
            }
            '#' if word.is_empty() && plain => break,
            ' ' | '\t' => end(&mut words, &mut word, &mut plain),
            // A sum, in which "<<" and ";" mean something else.
            '(' if rest.peek() == Some(&'(') => {
                end(&mut words, &mut word, &mut plain);
                let mut depth = 1;
                while depth > 0 {
                    match rest.next() {
                        Some('(') => depth += 1,
                        Some(')') => depth -= 1,
                        Some(_) => {}
                        None => break,
                    }
                }
                words.push(Word::Quoted);
            }
            ';' | '&' | '|' | '(' | ')' | '`' => {
                end(&mut words, &mut word, &mut plain);
                words.push(Word::Break(c));
            }
            '<' if rest.peek() == Some(&'<') => {
                rest.next();
                end(&mut words, &mut word, &mut plain);
                if rest.next_if_eq(&'<').is_some() {
                    continue;
                }
                rest.next_if_eq(&'-');
                while rest.next_if_eq(&' ').is_some() {}
                let mut name = String::new();
                while let Some(c) = rest.next_if(|c| !" \t;&|<>()".contains(*c)) {
                    if !"'\"\\".contains(c) {
                        name.push(c);
                    }
                }
                if !name.is_empty() {
                    words.push(Word::Heredoc(name));
                }
            }
            c => word.push(c),
        }
    }
    end(&mut words, &mut word, &mut plain);
    (words, false)
}

#[cfg(test)]
mod tests {
    use super::Block;

    fn open(lines: &[&str]) -> bool {
        let mut block = Block::default();
        for line in lines {
            block.read(line);
        }
        block.open()
    }

    #[test]
    fn a_block_is_open_until_its_own_end() {
        for lines in [
            &["for i in 1 2; do"][..],
            &["for ((i = 0; i < 3; i++)); do"],
            &["for i in done; do", "echo $i"],
            &["if test -e done"],
            &["if true", "then", "if false; then echo a; fi"],
            &["while read -r x", "do"],
            &["case $x in", "a) echo done ;;"],
            &["greet() {"],
            &["function greet {", "echo hi"],
            &["function greet", "echo hi"],
            &["foreach ($i in 1..3) {"],
            &["cat <<END", "END of it"],
            &["list=(", "one"],
            &["if (cd x); then", "echo a"],
            &["cat <<'END' > file", "it's"],
            &["for i in 1; do", "echo \"it's", "two\""],
        ] {
            assert!(open(lines), "{lines:?}");
        }
        for lines in [
            &["echo it's what I do;"][..],
            &["echo for", "echo if"],
            &["echo \"a; do\""],
            &["for i in 1 2; do echo $i; done"],
            &["for i in 1 2; do", "echo $i", "done > file"],
            &["if true; then", "read -r x; fi"],
            &["if true; then", "echo a", "else", "echo b", "fi"],
            &["case $x in", "a) echo a ;;", "esac"],
            &["function greet {", "echo hi", "}"],
            &["function greet", "echo hi", "end"],
            &["if ($x) {", "echo 1", "} else {", "echo 2", "}"],
            &["cat <<END", "for i in", "END"],
            &["cat <<<word"],
            &["list=(", "one", ")"],
            &["(cd x; ls)"],
            &["if (cd x); then", "echo a", "fi"],
            &["echo $((1 << 3))"],
            &["ls # if"],
        ] {
            assert!(!open(lines), "{lines:?}");
        }
    }
}
