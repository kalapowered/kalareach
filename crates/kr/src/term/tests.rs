// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A terminal that gets a snapshot and the output after it must end up like one that got all of the
//! output, on recordings of real programs and on random output.

use super::{Mark, Marked, Place, Settler, View};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{Color, NamedColor};
use kr_wire::TermSize;
use std::fmt::Write;

const SIZE: TermSize = TermSize { cols: 80, rows: 24 };

fn recording(name: &str) -> Vec<u8> {
    let path = format!("{}/testdata/term/{name}.raw", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(path).unwrap()
}

/// A cell as a person sees it. `last` is where wrapping counts: the last column, of every row but
/// the bottom one, which a snapshot can't mark as wrapped without scrolling.
fn cell(out: &mut String, cell: &Cell, alt: bool, last: bool) {
    let mut flags = cell.flags - Flags::LEADING_WIDE_CHAR_SPACER;
    // A wrapped flag on an empty cell is left over from erasing, and can't be seen.
    if alt || !last || cell.c == ' ' {
        flags -= Flags::WRAPLINE;
    }
    let c = if cell.c == '\t' { ' ' } else { cell.c };
    let link = cell.hyperlink().map(|link| link.uri().to_owned());
    let mut zero: String = cell.zerowidth().unwrap_or_default().iter().collect();
    // A joiner on an empty cell draws nothing.
    if c == ' ' && zero.chars().all(|c| c == '\u{200d}') {
        zero.clear();
    }
    let shows = c != ' '
        || cell.bg != Color::Named(NamedColor::Background)
        || flags.intersects(Flags::INVERSE | Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
        || link.is_some()
        || !zero.is_empty();
    if shows {
        let _ = write!(out, "{c}{zero}|{:?}|{:?}|{:?}|{:?}", cell.fg, cell.bg, flags, link);
    } else {
        let _ = write!(out, " {:?}", flags & Flags::WRAPLINE);
    }
    out.push(';');
}

/// Everything that a person or a program could tell apart. `wraps`: which rows go on in the next.
fn state(view: &mut View, wraps: bool) -> String {
    let alt = view.full_screen();
    let mut out = String::new();
    let emulator = view.emulator();
    let primary = |out: &mut String, grid: &alacritty_terminal::Grid<Cell>, alt: bool| {
        let top = -(grid.history_size() as i32);
        for line in top..grid.screen_lines() as i32 {
            let _ = write!(out, "\n{line}:");
            let mut column = 0;
            let end = if !wraps || line + 1 == grid.screen_lines() as i32 {
                usize::MAX
            } else {
                grid.columns() - 1
            };
            while column < grid.columns() {
                let at = &grid[Line(line)][Column(column)];
                // A wide character covers the next column, whatever an erase left there.
                if at.flags.contains(Flags::WIDE_CHAR) && column + 1 < grid.columns() {
                    cell(out, at, alt, column + 1 == end);
                    column += 2;
                } else if at.flags.intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER) {
                    let mut half = at.clone();
                    half.c = ' ';
                    half.flags -= Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER;
                    cell(out, &half, alt, column == end);
                    column += 1;
                } else {
                    cell(out, at, alt, column == end);
                    column += 1;
                }
            }
        }
    };
    if alt {
        emulator.with_primary(|grid, _| primary(&mut out, grid, false));
    }
    let grid = emulator.term.grid();
    primary(&mut out, grid, alt);
    let cursor = &grid.cursor;
    let _ = write!(out, "\ncursor {:?} {}", cursor.point, cursor.input_needs_wrap);
    let template = &cursor.template;
    let _ = write!(out, "\npen {:?} {:?} {:?}", template.fg, template.bg, template.flags);
    let _ = write!(out, "\nmode {:?}", *emulator.term.mode() - TermMode::VI);
    for index in 0..259 {
        if let Some(color) = emulator.term.colors()[index] {
            let _ = write!(out, "\ncolor {index} {color:?}");
        }
    }
    let _ = write!(out, "\ntitle {:?}", view.title());
    let _ = write!(out, "\nkeyboard {:?}", view.extra.keys);
    out
}

/// Erasing or shifting can leave half of a wide character. It looks the same without it, but what
/// is done to that row afterwards may come out differently.
fn halves(view: &mut View) -> bool {
    let wide = |cell: &Cell| cell.flags.contains(Flags::WIDE_CHAR);
    let spacer = |cell: &Cell| cell.flags.contains(Flags::WIDE_CHAR_SPACER);
    let any = |grid: &alacritty_terminal::Grid<Cell>| {
        (-(grid.history_size() as i32)..grid.screen_lines() as i32).any(|line| {
            let row = &grid[Line(line)][..];
            row.windows(2).any(|pair| wide(&pair[0]) != spacer(&pair[1]))
                || spacer(&row[0])
                || wide(&row[row.len() - 1])
        })
    };
    let emulator = view.emulator();
    emulator.with_primary(|grid, _| any(grid)) || any(emulator.term.grid())
}

/// Draws over the edges of whatever state is there, so that a wrong scroll region, saved cursor or
/// character set shows.
const PROBE: &[u8] = b"\x1b8probe lqk\r\n\n\n\x1b[999Bend\r\n\nx\x1b[?1049l\x1b8done\r\n\n";

/// Where two states first differ.
fn differ(a: &str, b: &str) -> String {
    let cells = |s: &str| s.split(['\n', ';']).map(str::to_owned).collect::<Vec<_>>();
    let (a, b) = (cells(a), cells(b));
    let at = a.iter().zip(&b).position(|(a, b)| a != b).unwrap_or(a.len().min(b.len()));
    let near = |s: &[String]| s[at.saturating_sub(3)..(at + 3).min(s.len())].join(" ; ");
    format!("cell {at} of {}/{}\n whole:   {}\n resumed: {}", a.len(), b.len(), near(&a), near(&b))
}

fn same(whole: &mut View, resumed: &mut View, wraps: bool, what: &str) {
    let (a, b) = (state(whole, wraps), state(resumed, wraps));
    assert!(a == b, "{what}: {}", differ(&a, &b));
    if halves(whole) {
        return;
    }
    // Draws over the edges of the state.
    whole.output(PROBE);
    resumed.output(PROBE);
    // A wrapped bottom row that has scrolled up by now was never marked as wrapped.
    let (a, b) = (state(whole, false), state(resumed, false));
    assert!(a == b, "{what} after probe: {}", differ(&a, &b));
}

/// Feeds the output in pieces of different sizes, takes a snapshot at `cut`, and goes on in a new
/// terminal from it.
/// `wraps`: compare which rows go on in the next. Random output leaves that mark in places that no
/// program does, where it can't be written down.
fn check(output: &[u8], size: TermSize, cut: usize, wraps: bool, what: &str) {
    let mut whole = View::new(size, 0, "here");
    whole.output(output);
    let mut first = View::new(size, 0, "here");
    for piece in output[..cut].chunks(1 + cut % 977) {
        first.output(piece);
    }
    let offset = first.offset() as usize;
    assert!(offset <= cut);
    // Half of a wide character can't be written down, and what follows may treat it differently.
    let half = halves(&mut first);
    let snapshot = first.snapshot();
    let mut resumed = View::restore(size, offset as u64, &snapshot, "here");
    assert_eq!(resumed.offset(), offset as u64);
    for piece in output[offset..].chunks(1 + cut % 613) {
        resumed.output(piece);
    }
    if !half {
        same(&mut whole, &mut resumed, wraps, &format!("{what}, cut at {cut}"));
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % below.max(1) as u64) as usize
    }

    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.next(of.len())]
    }
}

#[test]
fn snapshots_of_real_programs() {
    let names =
        ["vim", "htop", "less", "gitlog", "cargo", "unicode", "nano", "python", "claude", "codex"];
    for name in names {
        let output = recording(name);
        let mut random = Random(0x9e37_79b9 ^ name.len() as u64);
        let mut cuts =
            vec![0, 1, output.len() / 3, output.len() / 2, output.len() - 1, output.len()];
        cuts.extend((0..40).map(|_| random.next(output.len())));
        for cut in cuts {
            check(&output, SIZE, cut, true, name);
        }
    }
}

/// What the random output is made of. A program that pops nothing before it leaves the other screen
/// leaves its keyboard mode there, which a snapshot can't see.
fn sequences() -> Vec<&'static str> {
    vec![
        "a",
        "word ",
        "a much longer run of text that will wrap over the edge of the screen ",
        "中文字符",
        "é",
        "👨‍👩‍👧",
        "🎉",
        "\r\n",
        "\n",
        "\r",
        "\t",
        "\x08",
        "\x1b[0m",
        "\x1b[1;31m",
        "\x1b[44m",
        "\x1b[7m",
        "\x1b[4:3m",
        "\x1b[38;5;201m",
        "\x1b[38;2;1;2;3m",
        "\x1b[K",
        "\x1b[2K",
        "\x1b[J",
        "\x1b[2J",
        "\x1b[H",
        "\x1b[3;4H",
        "\x1b[999;999H",
        "\x1b[5A",
        "\x1b[5B",
        "\x1b[3C",
        "\x1b[3D",
        "\x1b[2;10r",
        "\x1b[r",
        "\x1b[L",
        "\x1b[M",
        "\x1b[3@",
        "\x1b[3P",
        "\x1b[3X",
        "\x1b[4h",
        "\x1b[4l",
        "\x1b[2S",
        "\x1b[2T",
        "\x1bM",
        "\x1b7",
        "\x1b8",
        "\x1b(0",
        "\x1b(B",
        "\x0e",
        "\x0f",
        "lqqk",
        "\x1b[?1049h",
        "\x1b[<99u\x1b[?1049l",
        "\x1b[?47h",
        "\x1b[<99u\x1b[?47l",
        "\x1b[?25l",
        "\x1b[?25h",
        "\x1b[?1h",
        "\x1b[?2004h",
        "\x1b[?1002h",
        "\x1b[?1006h",
        "\x1b[?7l",
        "\x1b[?7h",
        "\x1b[>1u",
        "\x1b[<u",
        "\x1b[=5u",
        "\x1b[=2;2u",
        "\x1b[>3u",
        "\x1b[<2u",
        "\x1b]8;;file:///tmp/a\x1b\\",
        "\x1b]8;;\x1b\\",
        "\x1b]0;title\x07",
        "\x1b]4;3;rgb:11/22/33\x07",
        "\x1b[?2026h",
        "\x1b[?2026l",
        "\x1b[?2031h",
        "\x1b[5 q",
        "\x1bc",
    ]
}

#[test]
fn a_wider_screen_keeps_the_oldest_lines() {
    // Two rows each at 80 columns, where they just fit. One each at 160, where less scrollback is
    // kept: all of it fits there too, also on a screen with fewer rows.
    let mut view = View::new(SIZE, 0, "here");
    for n in 0..2511 {
        view.output(format!("{n:04} {}\r\n", "x".repeat(150)).as_bytes());
    }
    view.size(TermSize { cols: 160, rows: 21 });
    let grid = view.emulator().term.grid();
    let top = Line(-(grid.history_size() as i32));
    let first: String = (0..4).map(|column| grid[top][Column(column)].c).collect();
    assert_eq!(first, "0000");
}

#[test]
fn snapshot_in_insert_mode() {
    let output = b"one two three\r\x1b[4hzero \x1b[4Cinserted\r\n\x1b[4lover\rOV";
    for cut in 0..=output.len() {
        check(output, SIZE, cut, true, "insert");
    }
}

#[test]
fn snapshot_in_a_scroll_region_with_origin_mode() {
    let output = b"\x1b[3;9r\x1b[?6h\x1b[2;5Hinside\r\n\n\n\n\n\n\n\n\nscrolled\x1b[1;1Htop";
    for cut in 0..=output.len() {
        check(output, SIZE, cut, true, "origin");
    }
}

#[test]
fn snapshots_of_random_output() {
    let sequences = sequences();
    let sizes = [TermSize { cols: 80, rows: 24 }, TermSize { cols: 13, rows: 5 }];
    for seed in 1..=300u64 {
        let mut random = Random(seed.wrapping_mul(0x2545_f491_4f6c_dd1d));
        let mut output = String::new();
        let mut alt = false;
        for _ in 0..random.next(400) {
            let next = random.pick(&sequences);
            // A hard reset is rare, or little would be left to compare. A cursor that was saved on
            // the other screen stays there after leaving, which a snapshot can't see.
            if (next == "\x1bc" && random.next(8) != 0) || (next == "\x1b7" && alt) {
                continue;
            }
            alt = match next {
                "\x1b[?1049h" | "\x1b[?47h" => true,
                "\x1b[<99u\x1b[?1049l" | "\x1b[<99u\x1b[?47l" | "\x1bc" => false,
                _ => alt,
            };
            output.push_str(next);
        }
        let output = output.into_bytes();
        for size in sizes {
            for _ in 0..4 {
                let cut = random.next(output.len() + 1);
                check(&output, size, cut, false, &format!("seed {seed}, {size:?}"));
            }
        }
    }
}

#[test]
fn marks_split_over_reads_and_from_elsewhere() {
    let output = b"\x1b]133;A;aid=here\x07$ \x1b]133;B;aid=here\x07\
        \x1b]133;C;cmdline_url=ssh%20box%20%22x%3By%22;aid=here\x07\r\n\
        \x1b]133;A;aid=there\x07\x1b]133;C;cmdline_url=ls;aid=there\x07\x1b]7;file://box/srv\x07\
        \x1bPtmux;\x1b\x1b]133;D;9;aid=here\x07\x1b\\\
        \x1b]133;A\x07\x1b]133;D;3\x07\
        \x1b]133;D;130;aid=here\x1b\\\x1b]7;file://here/Users/me/My%20Things\x07";
    let expected = [
        Mark::Prompt,
        Mark::Ready { asides: false, wipes: false },
        Mark::Started { line: Some("ssh box \"x;y\"".into()) },
        Mark::Ended { exit: Some(130) },
        Mark::Folder("/Users/me/My Things".into()),
    ];
    for step in [1, 2, 7, output.len()] {
        let mut view = View::new(SIZE, 0, "here");
        let marks: Vec<_> = output.chunks(step).flat_map(|piece| view.output(piece)).collect();
        for marked in &marks {
            let sequence = &output[marked.from as usize..marked.at as usize];
            assert_eq!(sequence[0], 0x1b);
        }
        let marks: Vec<_> =
            marks.into_iter().map(|m| m.mark).filter(|m| *m != Mark::Bell).collect();
        assert_eq!(marks, expected, "pieces of {step}");
    }
}

/// The line that a command starts with, where bash says the last one of its history again and can't
/// tell whether this is that line.
fn told(screen: TermSize, typed: &str, last: &str) -> Option<String> {
    let mut view = View::new(screen, 0, "here");
    view.output(
        format!("above\r\n\x1b]133;A;aid=here\x07$ \x1b]133;B;aid=here\x07{typed}").as_bytes(),
    );
    let marks = view.output(
        format!("\r\n\x1b]133;C;cmdline_url={last};again=1;aid=here\x07output\r\n").as_bytes(),
    );
    match marks.as_slice() {
        [Marked { mark: Mark::Started { line }, .. }] => line.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_hidden_line_has_no_name() {
    let wide = TermSize { cols: 40, rows: 5 };
    let narrow = TermSize { cols: 5, rows: 2 };
    for screen in [wide, narrow] {
        let told = |typed, last| told(screen, typed, last);
        assert_eq!(told("make test", "make%20test").as_deref(), Some("make test"));
        assert_eq!(told(" rm -rf build", "make%20test"), None);
        assert_eq!(told(" cd x && make test", "make%20test"), None);
        assert_eq!(told("echo 名前", "echo%20名前").as_deref(), Some("echo 名前"));
    }
    // Typed as `!!`, which bash writes out.
    let written = told(wide, "!!\r\nmake test", "make%20test");
    assert_eq!(written.as_deref(), Some("make test"));
}

#[test]
fn knows_whether_something_stands_at_the_prompt() {
    let wide = TermSize { cols: 40, rows: 5 };
    let narrow = TermSize { cols: 5, rows: 3 };
    for screen in [wide, narrow] {
        let mut view = View::new(screen, 0, "here");
        assert!(!view.at_prompt());
        view.output(b"above\r\n\x1b]133;A;aid=here\x07~/work $ ");
        assert!(!view.at_prompt());
        let marks = view.output(b"\x1b]133;B;aid=here;aside=1\x07");
        assert_eq!(marks[0].mark, Mark::Ready { asides: true, wipes: false });
        assert!(view.at_prompt());
        view.output("half 名".as_bytes());
        assert!(!view.at_prompt());
        // As a shell clears its line.
        view.output(b"\x08\x08\x08\x08\x08\x08\x08\x1b[J");
        assert_eq!(view.at_prompt(), screen.cols == 40);
        assert_eq!(view.output(b"\x1b]133;S;aid=here\x07")[0].mark, Mark::Aside);
        // The person went back to its start.
        view.output(b"half\x08\x08\x08\x08");
        assert!(!view.at_prompt());
        if screen.cols == 40 {
            // bash draws the prompt for that, with its mark.
            view.output(b"\r~/work $ \x1b]133;B;aid=here;aside=1\x07");
            assert!(!view.at_prompt());
        }
        view.output(b"\x1b[J");
        // A search has a line of its own that is as long as the prompt.
        view.output(b"\r(search)`");
        assert!(!view.at_prompt());
        // zsh tells only once it has drawn a line that comes back.
        view.output(b"\r\n\x1b]133;A;aid=here\x07$ half\x1b]133;B;aid=here;aside=1;typed=1\x07");
        assert!(!view.at_prompt());
    }
}

/// What bash prints with its PS1 and its PS2.
#[test]
fn bash_says_where_a_line_goes_on_and_where_a_command_is_over() {
    let marks = |view: &mut View, bytes: &str| -> Vec<Mark> {
        view.output(bytes.as_bytes()).into_iter().map(|marked| marked.mark).collect()
    };
    let mut view = View::new(SIZE, 0, "here");
    let ready = || Mark::Ready { asides: true, wipes: false };
    let first = "\x1b]133;A;aid=here\x07$ \x1b]133;B;aid=here;aside=1;ps1=1\x07";
    assert_eq!(marks(&mut view, first), [Mark::Prompt, ready()]);
    assert_eq!(marks(&mut view, "echo \\\r\n\x1b]133;P;k=s;aid=here\x07> "), [Mark::GoesOn]);
    // bash 3.2 may show PS1 there.
    let again = "\r\n$ \x1b]133;B;aid=here;aside=1;ps1=1;more=1\x07";
    assert_eq!(marks(&mut view, again), [Mark::GoesOn]);
    // Where somebody's PROMPT_COMMAND has lost ours, PS1 is all that comes after a command.
    let started = Mark::Started { line: Some("ls".into()) };
    assert_eq!(marks(&mut view, "\r\n\x1b]133;C;cmdline_url=ls;aid=here\x07"), [started]);
    // A shell in this one that was handed PS1.
    let inner = "$ \x1b]133;B;aid=here;aside=1;ps1=\x07";
    assert_eq!(marks(&mut view, inner), [ready()]);
    let bare = "\r\n$ \x1b]133;B;aid=here;aside=1;ps1=1\x07";
    assert_eq!(marks(&mut view, bare), [Mark::Prompt, ready()]);
    assert_eq!(marks(&mut view, bare), [ready()]);
}

#[test]
fn names_that_hide_keys_are_refused() {
    let mut view = View::new(SIZE, 0, "here");
    // A folder whose name would clear the line and run what is in it.
    let marks = view.output(b"\x1b]7;file://here/tmp/a%15curl%0D\x07");
    assert!(marks.is_empty(), "{marks:?}");
    let marks = view.output(b"\x1b]133;C;cmdline_url=ls%0Drm;aid=here\x07");
    assert_eq!(marks[0].mark, Mark::Started { line: None });
    let marks = view.output(b"\x1b]133;C;cmdline_url=for%20x%0Ado;aid=here\x07");
    assert_eq!(marks[0].mark, Mark::Started { line: Some("for x\ndo".into()) });
}

/// cmd's prompt says where it ends, and nothing of commands. It also stands in front of each line
/// that a batch file shows, where what follows says that it isn't at rest.
#[test]
fn a_prompt_that_something_was_shown_behind_is_left() {
    let prompt = b"\x1b]133;A;aid=here\x07C:\\>\x1b]133;B;aid=here;said=no\x07";
    let mut view = View::new(SIZE, 0, "here");
    assert!(!view.left_prompt());
    for step in [1, prompt.len()] {
        let marks: Vec<_> = prompt.chunks(step).flat_map(|piece| view.output(piece)).collect();
        // Not the `Ready` of a shell that marks its commands.
        assert_eq!(marks.iter().map(|m| &m.mark).collect::<Vec<_>>(), [&Mark::Prompt]);
        assert!(!view.left_prompt() && !view.begun());
        view.output(b"set /p x=name: ");
        assert!(view.begun());
        // With the cursor back at the prompt, and after a restart of the main process.
        view.output(b"\x1b[5G");
        assert!(view.begun());
        let mut later = View::restore(SIZE, 0, &view.snapshot(), "here");
        later.prompt_end.clone_from(&view.prompt_end);
        assert!(later.begun());
        view.output(b"\x1b[K");
        assert!(!view.begun() && !view.left_prompt());
        view.output(b"set /p x=name: ");
        view.output(b"\r\nname: ");
        assert!(view.left_prompt() && !view.begun());
        view.output(b"\r\n\r\n");
    }
    // A window of another height moves the row of a prompt at rest.
    view.output(&b"\r\n".repeat(30));
    view.output(prompt);
    view.size(TermSize { cols: 80, rows: 10 });
    assert!(!view.left_prompt());
    // Behind a prompt that ends with a new line, only the row says that a line was shown.
    view.output(b"\x1b]133;A;aid=here\x07C:\\\r\n\x1b]133;B;aid=here;said=no\x07");
    assert!(!view.left_prompt());
    view.output(b"pause >nul\r\n");
    assert!(view.left_prompt());
}

#[test]
fn a_windows_folder_is_written_as_windows_writes_it() {
    let mut view = View::new(SIZE, 0, "here");
    let marks = view.output(b"\x1b]7;file://PC/C%3A/Program%20Files/x\x07");
    assert_eq!(marks[0].mark, Mark::Folder(r"C:\Program Files\x".into()));
    // A shell that can only fill it in says it as it is.
    let marks = view.output(b"\x1b]7;file:///C:\\a%20b\x1b\\");
    assert_eq!(marks[0].mark, Mark::Folder(r"C:\a%20b".to_owned()));
}

/// What a command's raw output looks like when it is done.
fn settle(raw: &[u8], cols: u16) -> String {
    let mut settler = Settler::at(cols, None);
    settler.feed(raw);
    settler.tail(usize::MAX).0
}

#[test]
fn output_settles() {
    let raw = b"Downloading [=>   ] 25%\rDownloading [===> ] 75%\r\x1b[K\x1b[32mDone\x1b[0m\r\n\
        one\r\ntwo\r\n\x1b[2A\x1b[Kfirst\r\n\r\n\x08abc\x08\x08X\r\nPassword: ";
    assert_eq!(settle(raw, 40), "\x1b[0;32mDone\x1b[0m\nfirst\ntwo\naXc\nPassword:");
}

#[test]
fn an_answer_that_the_windows_console_places_stays_on_its_question() {
    // As ConPTY sends it for a command whose output begins on the second row of its screen.
    let raw = b"\x1b[0mName: \x1b[2;7HRiley\x1b[2;12H\r\ngot Riley\r\n";
    let mut settler = Settler::at(40, Some(Place { rows: 10, row: 1 }));
    settler.feed(raw);
    assert_eq!(settler.tail(usize::MAX), ("Name: Riley\ngot Riley".into(), false));
    settler.clear();
    settler.feed(raw);
    assert_eq!(settler.tail(usize::MAX), ("Name: Riley\ngot Riley".into(), false));
}

#[test]
fn a_cleared_settler_reads_like_a_new_one() {
    let mut settler = Settler::at(40, None);
    // More lines than fit on the screen, so that some are kept above it.
    settler.feed("earlier\r\n".repeat(300).as_bytes());
    // It ends in red, in a narrow scrolling part of the other screen, half way through a title.
    settler.feed(b"old\r\nlines\r\n\x1b[31mred\x1b[?1049h\x1b[2;3r\x1b]0;tit");
    settler.clear();
    let raw = b"new\r\n\r\nmore\r\n";
    settler.feed(raw);
    assert_eq!(settler.tail(usize::MAX).0, settle(raw, 40));
}

#[test]
fn questions_are_answered_only_once() {
    let mut view = View::new(SIZE, 0, "here");
    view.output(b"\x1b[5;7H\x1b[6n\x1b]11;?\x07\x1b[c");
    let replies = String::from_utf8(view.replies()).unwrap();
    assert_eq!(replies, "\x1b[5;7R\x1b]11;rgb:fdfd/fdfd/fcfc\x07\x1b[?6c");
    let snapshot = view.snapshot();
    let mut resumed = View::restore(SIZE, view.offset(), &snapshot, "here");
    assert!(resumed.replies().is_empty());
}

#[test]
fn a_snapshot_fits_what_a_phone_takes() {
    let mut view = View::new(TermSize { cols: 200, rows: 50 }, 0, "here");
    // Each letter in a colour of its own, which is about the longest that a cell gets.
    for line in 0..3000 {
        let row: String = (0..199)
            .map(|at| format!("\x1b[38;2;{};{};{}mx", line % 256, at, (line + at) % 256))
            .collect();
        view.output(format!("{row}\r\n").as_bytes());
    }
    view.output(b"\x1b[0mthe newest line");
    let drawn = view.snapshot();
    assert!(drawn.len() <= kr_wire::term::MAX - 8, "{}", drawn.len());
    assert!(drawn.windows(15).any(|window| window == b"the newest line"));
}

#[test]
fn output_cannot_make_it_fail_or_grow() {
    let mut view = View::new(SIZE, 0, "here");
    // The emulator's own stack of keyboard modes panics after 4096.
    view.output(&b"\x1b[>1u".repeat(10_000));
    view.output(b"\x1b[?u");
    assert_eq!(view.replies(), b"\x1b[?1u");

    // A title without end is cut, and what comes after it shows.
    let mut long = b"\x1b]2;".to_vec();
    long.resize(1 << 20, b't');
    let mut marks = Vec::new();
    for piece in long.chunks(4000).chain([&b"\x07after the title"[..]]) {
        marks.extend(view.output(piece));
    }
    let titles = marks.iter().filter_map(|marked| match &marked.mark {
        Mark::Title(title) => Some(title.len()),
        _ => None,
    });
    assert!(titles.into_iter().all(|length| length <= 1024));
    assert_eq!(view.text_rows().last().unwrap(), "");
    assert!(view.text_rows().iter().any(|row| row == "after the title"), "{:?}", view.text_rows());

    // Accents without end on one letter.
    let marks = "\u{301}".repeat(100_000);
    view.output(format!("\r\ne{marks}nd\x1b[1;1H{marks}").as_bytes());
    for line in 0..24 {
        let row = &view.emulator().term.grid()[Line(line)];
        for column in 0..80 {
            assert!(row[Column(column)].zerowidth().unwrap_or_default().len() <= 16);
        }
    }
    assert!(view.text_rows().iter().any(|row| row.ends_with("nd")));

    // Nor by repeating one, after a stray byte, with a move inside a sequence, or by way of the
    // string that goes through tmux.
    let accents = "\u{301}".repeat(16);
    let ways: [&[u8]; 4] = [b"\x1b[65535b", b"\x85", b"\x1b[\x08m", b"\x1bPtmux;\x1b\x1b]2;\x9c"];
    for way in ways {
        let mut view = View::new(SIZE, 0, "here");
        view.output(b"ee");
        for _ in 0..200 {
            view.output(accents.as_bytes());
            view.output(way);
        }
        for line in 0..24 {
            let row = &view.emulator().term.grid()[Line(line)];
            for column in 0..80 {
                let held = row[Column(column)].zerowidth().unwrap_or_default().len();
                assert!(held <= 32, "{held} after {way:?}");
            }
        }
    }
}

/// A snapshot in the middle of a string that the emulator stopped taking goes on the same way.
#[test]
fn a_snapshot_inside_a_very_long_string() {
    let mut output = b"before \x1b]2;".to_vec();
    output.resize(200 * 1024, b't');
    output.extend_from_slice(b"\x07 after \x1b]52;c;");
    output.resize(400 * 1024, b'A');
    output.extend_from_slice(b"\x1b\\ and after that");
    for cut in [20, 5000, 100_000, 200 * 1024 + 2, 300_000, 400 * 1024 + 1, output.len()] {
        check(&output, SIZE, cut, true, "long string");
    }
    let mut view = View::new(SIZE, 0, "here");
    view.output(&output);
    assert_eq!(view.text_rows()[0], "before  after  and after that");
}

#[test]
fn only_a_mode_that_the_command_set_says_that_it_reads_lines() {
    let mut view = View::new(SIZE, 0, "here");
    // Left on, as fish 3 has it when it prints the mark.
    view.output(b"\x1b[?2004h\x1b]133;C;aid=here\x07");
    assert!(view.bracketed_paste() && !view.reads_lines());
    view.output(b"\x1b[?2004l");
    assert!(!view.reads_lines());
    view.output(b"\x1b[?2004h>>> ");
    assert!(view.reads_lines());
}

#[test]
fn a_screen_that_was_ended_leaves_the_cursor_where_the_shell_had_it() {
    let mut view = View::new(SIZE, 0, "here");
    view.output(b"one\r\ntwo\r\n\x1b[?1049h\x1b[12;1Hscreen");
    view.output(super::SCREEN_UNDO.as_bytes());
    let line = view.emulator().with_primary(|grid, _| grid.cursor.point.line.0);
    assert_eq!(line, 2);
}
