// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A terminal app made of a pseudoconsole, with a shell in it where somebody types `kr`: the
//! window's raw console, the session, and the console as it is left behind.

#![cfg(windows)]

// Only part of what the phone tests use is needed here.
#[allow(dead_code)]
mod machine;

// Each of the two Windows tests uses part of it.
#[allow(dead_code)]
mod console;

use console::{Terminal, cmd, sessions};
use kr_wire::TermSize;
use machine::{Machine, SOON};
use std::time::Instant;

#[test]
fn kr_typed_in_a_console_shows_a_session_and_gives_the_console_back() {
    // With `kr main` there already, `kr` doesn't start one that would stay behind.
    let machine = Machine::start();
    let kr = env!("CARGO_BIN_EXE_kr");
    let mut terminal = Terminal::open(&machine.home, &cmd(), &["/d"]);
    terminal.until(">");
    terminal.type_in("chcp 437\r");
    terminal.until("437");
    terminal.type_in(&format!("\"{kr}\"\r"));
    // A shell of the same kind as the one that `kr` was typed into, inside a session.
    terminal.type_in("set KR_SESSION\r");
    terminal.until("KR_SESSION=");
    assert_eq!(sessions(&machine).len(), 1);
    terminal.type_in("set PROMPT=inside$G\r");
    terminal.until("inside>");

    // Arithmetic, so that the typed line doesn't hold the answer.
    terminal.type_in("set /a 4321*1000+1\r");
    terminal.until("4321001");
    // Letters that a code page would lose, typed and shown.
    terminal.type_in("echo h\u{e9}-\u{20ac}-\u{65e5}-\u{1d518}-%KR_NONE%done\r");
    terminal.until("h\u{e9}-\u{20ac}-\u{65e5}-\u{1d518}-%KR_NONE%done");

    // Ctrl-C reaches the program in the session, and the window stays.
    terminal.type_in("ping -n 100 127.0.0.1\r");
    terminal.until("TTL=");
    terminal.type_in("\x03");
    terminal.type_in("set /a 7*1000+2\r");
    terminal.until("7002");

    // The session takes the window's new size with what is typed.
    terminal.console.resize(TermSize { cols: 101, rows: 33 });
    std::thread::sleep(std::time::Duration::from_secs(1));
    terminal.type_in("mode con\r");
    terminal.until("Columns:101");

    // Typed again inside, it says what runs instead of starting a session in a session.
    terminal.type_in(&format!("\"{kr}\"\r"));
    terminal.until("kr");
    terminal.type_in("set /a 8*1000+3\r");
    terminal.until("8003");
    assert_eq!(sessions(&machine).len(), 1);

    // The end of the session gives the console back as it was, code page and all.
    terminal.type_in("exit\r");
    // The prompt of the shell outside, which shows the folder.
    let folder = machine.home.file_name().unwrap().to_string_lossy().into_owned();
    terminal.until(&format!("{folder}>"));
    terminal.type_in("set KR_SESSION\r");
    terminal.until("KR_SESSIONnotdefined");
    terminal.type_in("chcp\r");
    terminal.until("437");
}

#[test]
fn a_session_outlives_its_window_and_opens_in_another() {
    let mut machine = Machine::start();
    let kr = env!("CARGO_BIN_EXE_kr");
    let mut first = Terminal::open(&machine.home, &cmd(), &["/d"]);
    first.until(">");
    first.type_in(&format!("\"{kr}\"\r"));
    first.type_in("set /a 6*1000+4\r");
    first.until("6004");
    let session = sessions(&machine).pop().unwrap();
    // The window is closed, as by its close button.
    drop(first);
    std::thread::sleep(std::time::Duration::from_secs(5));
    assert_eq!(sessions(&machine), std::slice::from_ref(&session));

    // Somebody else takes the name that the main process had, which others can see while it runs.
    // The next one starts under another.
    let mut taken = None;
    machine.restart_after(|home| {
        let socket = home.join(".kalareach").join("run").join("main");
        taken = kr_hold::windows::pipe::Listener::bind(&socket).unwrap();
    });
    assert!(taken.is_some());
    assert_eq!(sessions(&machine), std::slice::from_ref(&session));

    let mut second = Terminal::open(&machine.home, &cmd(), &["/d"]);
    second.until(">");
    second.type_in(&format!("\"{kr}\" window {session}\r"));
    // What was on the screen is there again, and the shell goes on.
    second.until("6004");
    second.type_in("set /a 9*1000+5\r");
    second.until("9005");
    second.type_in("exit\r");
    let start = Instant::now();
    while !sessions(&machine).is_empty() {
        assert!(start.elapsed() < SOON, "the session didn't end");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
