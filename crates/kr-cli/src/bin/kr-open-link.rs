//! The program a session's `BROWSER` names, which hands one web address to the owner's phone.
//!
//! It is run with the address as its last argument, writes nothing, opens nothing, and always ends
//! with a failing status, so a program that asked for a browser keeps its own route and prints the
//! address itself. See [`kr_cli::open_link`].

use std::process::ExitCode;

fn main() -> ExitCode {
    // A program of an installed release holds that release while it runs, and answers by a
    // deadline: one whose release is being removed or replaced does not start, and does not wait.
    let Ok(_held) = kr_ipc::install::this_process_without_waiting() else {
        return ExitCode::FAILURE;
    };
    let Some(address) = kr_cli::open_link::address_asked(std::env::args_os().skip(1)) else {
        return ExitCode::FAILURE;
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return ExitCode::FAILURE;
    };
    // Whether the worker took the address changes nothing here: the status is the same.
    let _taken = runtime.block_on(kr_cli::open_link::offer(address));
    ExitCode::FAILURE
}
