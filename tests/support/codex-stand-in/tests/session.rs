//! The stand-in speaks the pinned release's protocol on both sides.
//!
//! The server is driven over pipes, the terminal against a gateway the test plays: it accepts the
//! terminal's WebSocket and relays each message to and from a server of the stand-in's own, or
//! sends the terminal frames of its own making.

use std::process::Stdio;
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio_websockets::{Message, ServerBuilder};

mod common;

#[cfg(windows)]
use common::windows::EndsGroup;
use common::{Gateway, remove_tree};

const PROGRAM: &str = env!("CARGO_BIN_EXE_codex-stand-in");

/// A binary that was just built can take the system most of a minute to start the first time.
const WAIT: Duration = Duration::from_secs(180);

/// The command the server starts: a shell that starts a process of its own and waits for it.
#[cfg(unix)]
const COMMAND: &str = r#"["/bin/sh", "-c", "sleep 120 & wait"]"#;
#[cfg(windows)]
const COMMAND: &str = r#"["cmd.exe", "/d", "/c", "ping -n 120 127.0.0.1 >nul"]"#;

/// The variable that names a run's temporary directory.
const TEMPORARY: &str = if cfg!(windows) { "TEMP" } else { "TMPDIR" };

/// What the command a turn asks to run writes: a line, as the shell ends it.
const RAN: &str = if cfg!(windows) { "ran\r\n" } else { "ran\n" };

/// Ends a server the way its terminal does, by closing its input, and waits for it to go. It ends
/// its commands first, and can do that only while its input is open: a server that is killed
/// leaves its command, which runs in a session of its own.
async fn ends_with_its_input(mut child: Child, stdin: ChildStdin) {
    drop(stdin);
    let status = tokio::time::timeout(WAIT, child.wait())
        .await
        .expect("the server ends with its input")
        .expect("waited");
    assert!(status.success());
}

fn server(variants: &str, command: Option<&str>) -> Child {
    let mut server = Command::new(PROGRAM);
    server
        .args(["app-server", "--listen", "stdio://"])
        .env("STAND_IN", variants)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(command) = command {
        server.env("STAND_IN_COMMAND", command);
    }
    server.spawn().expect("the server starts")
}

async fn write(stdin: &mut ChildStdin, frame: &Value) {
    stdin
        .write_all(format!("{frame}\n").as_bytes())
        .await
        .expect("the server reads");
}

async fn next<R: tokio::io::AsyncBufRead + Unpin>(lines: &mut tokio::io::Lines<R>) -> Value {
    let line = tokio::time::timeout(WAIT, lines.next_line())
        .await
        .expect("the server writes")
        .expect("it is readable")
        .expect("it has not ended");
    serde_json::from_str(&line).expect("a frame")
}

fn initialize() -> Value {
    json!({"id":"initialize","method":"initialize","params":{
        "clientInfo":{"name":"test","title":null,"version":"0"},
        "capabilities":{"experimentalApi":true,"requestAttestation":false,"optOutNotificationMethods":null}}})
}

fn turn_request(thread: &str) -> Value {
    json!({"id":3,"method":"turn/start","params":{
        "threadId":thread,"input":[{"type":"text","text":"go","text_elements":[]}]}})
}

#[cfg(unix)]
fn status_of(command: &str, arguments: &[&str]) -> Option<String> {
    let output = std::process::Command::new(command)
        .args(arguments)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The processes of the command the server started that are running now, as numbers: its process
/// group on Unix, and on Windows the command and everything below it.
fn members(started: &str) -> Vec<String> {
    #[cfg(unix)]
    {
        status_of("/usr/bin/pgrep", &["-g", started]).map_or_else(Vec::new, |members| {
            members.lines().map(str::to_owned).collect()
        })
    }
    #[cfg(windows)]
    {
        started.parse().map_or_else(
            |_| Vec::new(),
            |root| {
                common::windows::tree(root)
                    .iter()
                    .map(u32::to_string)
                    .collect()
            },
        )
    }
}

/// Waits until the command's group holds the command and a process of its own, and names them.
async fn group_of_two(started: &str) -> Vec<String> {
    tokio::time::timeout(WAIT, async {
        loop {
            let group = members(started);
            if group.len() >= 2 {
                return group;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the command's group holds the command and a process of its own")
}

/// Waits until none of the command's group is left, where `seen` names what it held. An ended
/// process is collected by whatever adopted it, which is not at the same moment.
async fn nothing_left(started: &str, seen: &[String]) {
    tokio::time::timeout(WAIT, async {
        loop {
            #[cfg(unix)]
            let left = !members(started).is_empty();
            #[cfg(windows)]
            let left = seen
                .iter()
                .any(|member| member.parse().is_ok_and(common::windows::running));
            if !left {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("nothing of the command's group is left");
    let _ = (started, seen);
}

/// Whether the command leads a process group of its own on Unix, and on Windows runs in a job of
/// its own, which the server says on its error stream after it names the command.
fn leads_its_own_group(started: &str, said: &[String]) -> bool {
    #[cfg(unix)]
    {
        let _ = said;
        status_of("/bin/ps", &["-o", "pgid=", "-p", started]).as_deref() == Some(started)
    }
    #[cfg(windows)]
    {
        said.contains(&format!(
            "stand-in: command {started} runs in a job of its own"
        ))
    }
}

/// The text a turn gives to run a command that appends a line to `output`. On a POSIX shell the
/// path is one quoted word, so a folder whose name holds a blank or a quote is still the one
/// appended to.
fn echo_into(output: &std::path::Path) -> String {
    if cfg!(windows) {
        format!("echo ran>> {}", output.display())
    } else {
        format!("echo ran >> {}", quoted(output))
    }
}

/// Makes the root of a run: a directory only this account reaches, with the run's temporary
/// directory in it.
fn make_a_runs_root(root: &std::path::Path) {
    #[cfg(unix)]
    {
        std::fs::create_dir_all(root.join("tmp")).expect("a run");
        std::fs::set_permissions(root, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .expect("the mode of a run's root");
    }
    #[cfg(windows)]
    {
        kr_ipc::paths::create_private_directory(root).expect("a run's root");
        std::fs::create_dir_all(root.join("tmp")).expect("a run");
    }
}

/// The server answers a session's requests, asks for one approval and completes the turn when it
/// is answered; it answers a frame the pinned release would not write with an error; its command
/// leads a group of its own, and the command and what it started end with the server's input.
#[tokio::test]
async fn the_server_runs_a_turn_and_ends_its_commands_with_its_input() {
    let mut child = server("", Some(COMMAND));
    let mut stdin = child.stdin.take().expect("stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let mut errors = BufReader::new(child.stderr.take().expect("stderr")).lines();

    write(&mut stdin, &initialize()).await;
    assert_eq!(next(&mut lines).await["id"], "initialize");
    assert_eq!(
        next(&mut lines).await["method"],
        "remoteControl/status/changed"
    );
    write(&mut stdin, &json!({"method":"initialized"})).await;
    write(
        &mut stdin,
        &json!({"id":1,"method":"account/read","params":{}}),
    )
    .await;
    assert_eq!(next(&mut lines).await["result"]["requiresOpenaiAuth"], true);

    // A request the pinned release's schema does not allow is answered with an error.
    write(
        &mut stdin,
        &json!({"id":9,"method":"turn/start","params":{"threadId":5,"input":[]}}),
    )
    .await;
    let refused = next(&mut lines).await;
    assert_eq!(refused["id"], 9);
    assert!(refused.get("error").is_some(), "{refused}");

    write(
        &mut stdin,
        &json!({"id":2,"method":"thread/start","params":{}}),
    )
    .await;
    assert!(next(&mut lines).await["result"]["thread"]["id"].is_string());
    assert_eq!(next(&mut lines).await["method"], "thread/started");
    write(&mut stdin, &turn_request("thread-1")).await;
    assert!(next(&mut lines).await["result"]["turn"].is_object());
    assert_eq!(next(&mut lines).await["method"], "turn/started");
    let asked = next(&mut lines).await;
    assert_eq!(asked["method"], "item/commandExecution/requestApproval");
    write(
        &mut stdin,
        &json!({"id":asked["id"],"result":{"decision":"accept"}}),
    )
    .await;
    // The server says the request was answered before it ends the turn.
    let resolved = next(&mut lines).await;
    assert_eq!(resolved["method"], "serverRequest/resolved");
    assert_eq!(resolved["params"]["requestId"], asked["id"]);
    assert_eq!(next(&mut lines).await["method"], "turn/completed");

    // The command leads a group of its own, with a process of its own in it; both are gone when
    // the server's input has ended and the server has gone.
    let started = loop {
        let line = tokio::time::timeout(WAIT, errors.next_line())
            .await
            .expect("the server says it started the command")
            .expect("readable")
            .expect("not ended");
        if let Some(pid) = line.strip_prefix("stand-in: started command ") {
            break pid.trim().to_owned();
        }
    };
    // The command's group is ended by this guard if the test stops before the server has ended it,
    // since the server can end it only while its input is open.
    let mut ending = EndsGroup(Some(started.clone()));
    // Where a command runs in a job, the server says whether it does on the line after the one that
    // names the command.
    #[cfg(unix)]
    let said: Vec<String> = Vec::new();
    #[cfg(windows)]
    let said = vec![
        tokio::time::timeout(WAIT, errors.next_line())
            .await
            .expect("the server says where its command runs")
            .expect("readable")
            .expect("not ended"),
    ];
    let group = group_of_two(&started).await;
    assert!(group.contains(&started), "{group:?}");
    assert!(leads_its_own_group(&started, &said), "{said:?}");
    drop(stdin);
    let status = tokio::time::timeout(WAIT, child.wait())
        .await
        .expect("the server ends with its input")
        .expect("waited");
    assert!(status.success());
    nothing_left(&started, &group).await;
    ending.0 = None;
}

/// The server ends its commands when its input ends even where nothing reads its error stream any
/// more: a reader that has gone does not stop it before it has ended them.
#[tokio::test]
async fn the_server_ends_its_commands_when_nothing_reads_its_error_stream() {
    let mut child = server("", Some(COMMAND));
    let mut stdin = child.stdin.take().expect("stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let mut errors = BufReader::new(child.stderr.take().expect("stderr")).lines();
    write(&mut stdin, &initialize()).await;
    assert_eq!(next(&mut lines).await["id"], "initialize");
    assert_eq!(
        next(&mut lines).await["method"],
        "remoteControl/status/changed"
    );
    write(&mut stdin, &json!({"method":"initialized"})).await;
    write(
        &mut stdin,
        &json!({"id":2,"method":"thread/start","params":{}}),
    )
    .await;
    assert!(next(&mut lines).await["result"]["thread"]["id"].is_string());
    assert_eq!(next(&mut lines).await["method"], "thread/started");
    write(&mut stdin, &turn_request("thread-1")).await;
    assert!(next(&mut lines).await["result"]["turn"].is_object());
    assert_eq!(next(&mut lines).await["method"], "turn/started");
    // The turn waits for an approval nobody gives, with its command started.
    assert_eq!(
        next(&mut lines).await["method"],
        "item/commandExecution/requestApproval"
    );
    let started = loop {
        let line = tokio::time::timeout(WAIT, errors.next_line())
            .await
            .expect("the server says it started the command")
            .expect("readable")
            .expect("not ended");
        if let Some(pid) = line.strip_prefix("stand-in: started command ") {
            break pid.trim().to_owned();
        }
    };
    // The command's group is ended by this guard if the server does not end it.
    let mut ending = EndsGroup(Some(started.clone()));
    let group = group_of_two(&started).await;
    // Nothing reads the error stream now; then the input ends.
    drop(errors);
    drop(stdin);
    let status = tokio::time::timeout(WAIT, child.wait())
        .await
        .expect("the server ends with its input")
        .expect("waited");
    assert!(status.success(), "{status}");
    nothing_left(&started, &group).await;
    ending.0 = None;
}

/// The server steers and interrupts the turn it runs only when the request names it, clears the
/// approval the turn waits on when it interrupts it, resumes, forks and unsubscribes from threads
/// under identifiers of its own, and runs a later turn to its end at once. Every frame it writes is
/// one the pinned release's schemas allow, which the server itself checks.
#[tokio::test]
async fn the_server_steers_interrupts_resumes_forks_and_unsubscribes() {
    let mut child = server("", None);
    let mut stdin = child.stdin.take().expect("stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();

    write(&mut stdin, &initialize()).await;
    assert_eq!(next(&mut lines).await["id"], "initialize");
    assert_eq!(
        next(&mut lines).await["method"],
        "remoteControl/status/changed"
    );
    write(&mut stdin, &json!({"method":"initialized"})).await;
    write(
        &mut stdin,
        &json!({"id":2,"method":"thread/start","params":{}}),
    )
    .await;
    assert_eq!(next(&mut lines).await["result"]["thread"]["id"], "thread-1");
    assert_eq!(next(&mut lines).await["method"], "thread/started");

    // A turn that waits for an approval.
    write(&mut stdin, &turn_request("thread-1")).await;
    assert_eq!(next(&mut lines).await["result"]["turn"]["id"], "turn-1");
    assert_eq!(next(&mut lines).await["method"], "turn/started");
    let asked = next(&mut lines).await;
    assert_eq!(asked["method"], "item/commandExecution/requestApproval");

    // A steer that names another turn is refused, and one that names the running turn answers it.
    write(
        &mut stdin,
        &json!({"id":"s1","method":"turn/steer","params":{
            "threadId":"thread-1","expectedTurnId":"turn-9",
            "input":[{"type":"text","text":"other","text_elements":[]}]}}),
    )
    .await;
    assert!(next(&mut lines).await.get("error").is_some());
    write(
        &mut stdin,
        &json!({"id":"s2","method":"turn/steer","params":{
            "threadId":"thread-1","expectedTurnId":"turn-1",
            "input":[{"type":"text","text":"the other file","text_elements":[]}]}}),
    )
    .await;
    assert_eq!(next(&mut lines).await["result"]["turnId"], "turn-1");

    // An interrupt that names the running turn clears the approval and completes the turn as
    // interrupted; the terminal that answers the cleared approval late is not an error.
    write(
        &mut stdin,
        &json!({"id":"i1","method":"turn/interrupt","params":{
            "threadId":"thread-1","turnId":"turn-1"}}),
    )
    .await;
    assert!(next(&mut lines).await["result"].is_object());
    let resolved = next(&mut lines).await;
    assert_eq!(resolved["method"], "serverRequest/resolved");
    assert_eq!(resolved["params"]["requestId"], asked["id"]);
    let completed = next(&mut lines).await;
    assert_eq!(completed["method"], "turn/completed");
    assert_eq!(completed["params"]["turn"]["status"], "interrupted");
    write(
        &mut stdin,
        &json!({"id":asked["id"],"result":{"decision":"accept"}}),
    )
    .await;
    // Nothing is running now, so a second interrupt is refused.
    write(
        &mut stdin,
        &json!({"id":"i2","method":"turn/interrupt","params":{
            "threadId":"thread-1","turnId":"turn-1"}}),
    )
    .await;
    assert!(next(&mut lines).await.get("error").is_some());

    // A later turn runs to its end at once, and asks for nothing.
    write(
        &mut stdin,
        &json!({"id":"t2","method":"turn/start","params":{
            "threadId":"thread-1","input":[{"type":"text","text":"again","text_elements":[]}]}}),
    )
    .await;
    assert_eq!(next(&mut lines).await["result"]["turn"]["id"], "turn-2");
    assert_eq!(next(&mut lines).await["method"], "turn/started");
    assert_eq!(next(&mut lines).await["method"], "turn/completed");

    // Forking makes a thread of its own; resuming one that is known answers with that thread;
    // unsubscribing from it says the thread was unloaded.
    write(
        &mut stdin,
        &json!({"id":"f1","method":"thread/fork","params":{"threadId":"thread-1"}}),
    )
    .await;
    assert_eq!(next(&mut lines).await["result"]["thread"]["id"], "thread-2");
    assert_eq!(next(&mut lines).await["method"], "thread/started");
    write(
        &mut stdin,
        &json!({"id":"r1","method":"thread/resume","params":{"threadId":"thread-1"}}),
    )
    .await;
    assert_eq!(next(&mut lines).await["result"]["thread"]["id"], "thread-1");
    write(
        &mut stdin,
        &json!({"id":"u1","method":"thread/unsubscribe","params":{"threadId":"thread-1"}}),
    )
    .await;
    assert_eq!(next(&mut lines).await["result"]["status"], "unsubscribed");
    let closed = next(&mut lines).await;
    assert_eq!(closed["method"], "thread/closed");
    assert_eq!(closed["params"]["threadId"], "thread-1");
    write(
        &mut stdin,
        &json!({"id":"r2","method":"thread/resume","params":{"threadId":"thread-7"}}),
    )
    .await;
    assert!(next(&mut lines).await.get("error").is_some());
    drop(stdin);
    let status = tokio::time::timeout(WAIT, child.wait())
        .await
        .expect("the server ends with its input")
        .expect("waited");
    assert!(status.success());
}

/// Ends the process group a test names, when the test stops before it has been ended.
#[cfg(unix)]
struct EndsGroup(Option<String>);

#[cfg(unix)]
impl Drop for EndsGroup {
    fn drop(&mut self) {
        let group = self
            .0
            .take()
            .and_then(|group| group.parse::<i32>().ok())
            .and_then(rustix::process::Pid::from_raw);
        if let Some(group) = group {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }
}

/// The server keeps the order the pinned release requires: nothing before `initialize`, no second
/// `initialize`, nothing before `initialized`, and a turn only on a thread it started.
#[tokio::test]
async fn the_server_keeps_the_order_of_a_session() {
    let mut child = server("", None);
    let mut stdin = child.stdin.take().expect("stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let refused = |reply: &Value, id: &Value| {
        assert_eq!(&reply["id"], id, "{reply}");
        assert!(reply.get("error").is_some(), "{reply}");
    };

    write(
        &mut stdin,
        &json!({"id":1,"method":"account/read","params":{}}),
    )
    .await;
    refused(&next(&mut lines).await, &json!(1));
    write(&mut stdin, &initialize()).await;
    assert_eq!(next(&mut lines).await["id"], "initialize");
    assert_eq!(
        next(&mut lines).await["method"],
        "remoteControl/status/changed"
    );
    write(&mut stdin, &initialize()).await;
    refused(&next(&mut lines).await, &json!("initialize"));
    // Between `initialize` and `initialized`.
    write(
        &mut stdin,
        &json!({"id":2,"method":"account/read","params":{}}),
    )
    .await;
    refused(&next(&mut lines).await, &json!(2));
    write(&mut stdin, &json!({"method":"initialized"})).await;
    // A turn on a thread nobody started.
    write(&mut stdin, &turn_request("thread-9")).await;
    refused(&next(&mut lines).await, &json!(3));
    write(
        &mut stdin,
        &json!({"id":4,"method":"account/read","params":{}}),
    )
    .await;
    assert_eq!(next(&mut lines).await["id"], 4);
}

/// What the server cannot answer ends it with a status, so that a gateway that changes a frame is
/// found: a notification of the wrong direction, a response to nothing, an identifier that is not
/// the protocol's, and an `initialized` where the pinned release takes none.
#[tokio::test]
async fn the_server_ends_with_a_status_on_a_frame_it_cannot_answer() {
    for (what, frames) in [
        (
            "a notification of the server's own kind",
            vec![
                json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"u","items":[],"status":"completed"}}}),
            ],
        ),
        ("a response to nothing", vec![json!({"id":77,"result":{}})]),
        (
            "a fraction for an identifier",
            vec![json!({"id":1.5,"method":"account/read","params":{}})],
        ),
        (
            "a whole number written as a fraction",
            vec![json!({"id":1.0,"method":"account/read","params":{}})],
        ),
        (
            "an integer past 64 bits",
            vec![
                serde_json::from_str(
                    r#"{"id":9223372036854775808,"method":"account/read","params":{}}"#,
                )
                .expect("JSON"),
            ],
        ),
        (
            "an `initialized` before `initialize`",
            vec![json!({"method":"initialized"})],
        ),
        ("a line that is not JSON", vec![]),
    ] {
        let mut child = server("", None);
        let mut stdin = child.stdin.take().expect("stdin");
        for frame in &frames {
            write(&mut stdin, frame).await;
        }
        if frames.is_empty() {
            stdin.write_all(b"not json\n").await.expect("written");
        }
        let status = tokio::time::timeout(WAIT, child.wait())
            .await
            .unwrap_or_else(|_| panic!("{what} ends the server"))
            .expect("waited");
        assert_eq!(status.code(), Some(3), "{what}");
    }
    // The control: a request with a `jsonrpc` member, which the pinned release does not write, is
    // answered with an error and the server goes on.
    let mut child = server("", None);
    let mut stdin = child.stdin.take().expect("stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    write(
        &mut stdin,
        &json!({"jsonrpc":"2.0","id":5,"method":"account/read","params":{}}),
    )
    .await;
    let refused = next(&mut lines).await;
    assert_eq!(refused["id"], 5);
    assert!(refused.get("error").is_some(), "{refused}");
}

/// A request to start a turn with `text` as its input.
fn turn_asking(id: u64, thread: &str, text: &str) -> Value {
    json!({"id":id,"method":"turn/start","params":{
        "threadId":thread,"input":[{"type":"text","text":text,"text_elements":[]}]}})
}

/// Reads frames until the turn completes, answering its approval, and returns the text of each
/// message the agent wrote in it.
async fn messages_of_the_turn<R: tokio::io::AsyncBufRead + Unpin>(
    stdin: &mut ChildStdin,
    lines: &mut tokio::io::Lines<R>,
) -> Vec<String> {
    let mut messages = Vec::new();
    loop {
        let frame = next(lines).await;
        match frame["method"].as_str() {
            Some("item/agentMessage/delta") => messages.push(
                frame["params"]["delta"]
                    .as_str()
                    .expect("a text")
                    .to_owned(),
            ),
            Some("item/commandExecution/requestApproval") => {
                write(
                    stdin,
                    &json!({"id":frame["id"],"result":{"decision":"accept"}}),
                )
                .await;
            }
            Some("turn/completed") => return messages,
            _ => {}
        }
    }
}

/// Under `answer-the-sum`, a turn whose input asks `What is A plus B?` is answered with the sum,
/// worked out from the input, as a message of the turn before it ends, whether the turn is the
/// first or one somebody else started; an input that asks no such thing is answered with nothing,
/// and so is every turn where the variant is not named.
#[tokio::test]
async fn the_server_answers_the_sum_a_turn_asks_for_only_under_the_variant() {
    let question = |first: u64, second: u64| {
        format!("(mark) What is {first} plus {second}? Reply with only the number.")
    };
    for (variants, first_text, second_text, first_answer, second_answer) in [
        (
            "answer-the-sum",
            question(612, 1034),
            question(777, 1999),
            vec!["1646"],
            vec!["2776"],
        ),
        (
            "answer-the-sum",
            "go".to_owned(),
            "What is 12 plus x? Reply with only the number.".to_owned(),
            vec![],
            vec![],
        ),
        ("", question(612, 1034), question(777, 1999), vec![], vec![]),
    ] {
        let mut child = server(variants, Some(COMMAND));
        let mut stdin = child.stdin.take().expect("stdin");
        let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
        write(&mut stdin, &initialize()).await;
        assert_eq!(next(&mut lines).await["id"], "initialize");
        assert_eq!(
            next(&mut lines).await["method"],
            "remoteControl/status/changed"
        );
        write(&mut stdin, &json!({"method":"initialized"})).await;
        write(
            &mut stdin,
            &json!({"id":2,"method":"thread/start","params":{}}),
        )
        .await;
        assert!(next(&mut lines).await["result"]["thread"]["id"].is_string());
        assert_eq!(next(&mut lines).await["method"], "thread/started");
        write(&mut stdin, &turn_asking(3, "thread-1", &first_text)).await;
        assert_eq!(
            messages_of_the_turn(&mut stdin, &mut lines).await,
            first_answer,
            "the first turn, variants {variants:?}, asked {first_text:?}"
        );
        write(&mut stdin, &turn_asking(4, "thread-1", &second_text)).await;
        assert_eq!(
            messages_of_the_turn(&mut stdin, &mut lines).await,
            second_answer,
            "a later turn, variants {variants:?}, asked {second_text:?}"
        );
        ends_with_its_input(child, stdin).await;
    }
}

/// Every `.jsonl` file below `directory`, with its place relative to it.
fn jsonl_files(directory: &std::path::Path) -> Vec<(std::path::PathBuf, String)> {
    let mut found = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.map(|entry| entry.expect("an entry")) {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
            {
                let text = std::fs::read_to_string(&path).expect("the record is text");
                found.push((
                    path.strip_prefix(directory).expect("below").to_path_buf(),
                    text,
                ));
            }
        }
    }
    found
}

/// Under `write-the-record`, a turn whose input holds text is recorded as the agent's own record
/// is: a file for the thread below `sessions/<year>/<month>/<day>` in the directory `CODEX_HOME`
/// names, a line that marks the turn's start and a line that holds the prompt; a turn with no text
/// (the terminal's own, with no prompt typed), a server where the variant is not named and one
/// with no `CODEX_HOME` write nothing, and neither does a server whose `CODEX_HOME` is relative,
/// has a `..` part or lies outside the run (the directory its temporary directory lies in), or whose
/// temporary directory is not set.
#[tokio::test]
async fn the_server_records_a_turn_with_a_prompt_in_the_agents_folder_only_under_the_variant() {
    let question = "(mark) What is 612 plus 1034? Reply with only the number.";
    // The run's root: its temporary directory and its agent folder lie in it. What lies outside it
    // is a directory beside it.
    // The root has the name and the mode only a run's root has, on a path that holds no link.
    let temporary = std::fs::canonicalize(std::env::temp_dir()).expect("the temporary directory");
    let home = temporary.join(format!("krm-{:08x}", std::process::id()));
    let outside = temporary.join(format!("kr-si-outside-{}", std::process::id()));
    let sideways = home
        .join("agent/..")
        .join("..")
        .join(outside.file_name().expect("a name"))
        .join("agent");
    for (variants, folder, records) in [
        ("write-the-record", Some(home.join("agent")), true),
        ("", Some(home.join("agent")), false),
        ("write-the-record", None, false),
        // Relative: it would resolve from the directory the server runs in.
        (
            "write-the-record",
            Some(std::path::PathBuf::from("agent")),
            false,
        ),
        ("write-the-record", Some(std::path::PathBuf::new()), false),
        ("write-the-record", Some(sideways), false),
        ("write-the-record", Some(outside.join("agent")), false),
    ] {
        remove_tree(&home);
        remove_tree(&outside);
        make_a_runs_root(&home);
        std::fs::create_dir_all(&outside).expect("a directory outside it");
        let mut command = Command::new(PROGRAM);
        command
            .args(["app-server", "--listen", "stdio://"])
            .env("STAND_IN", variants)
            .env("STAND_IN_COMMAND", COMMAND)
            .env(TEMPORARY, home.join("tmp"))
            .current_dir(&home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(folder) = &folder {
            command.env("CODEX_HOME", folder);
        } else {
            command.env_remove("CODEX_HOME");
        }
        let mut child = command.spawn().expect("the server starts");
        let mut stdin = child.stdin.take().expect("stdin");
        let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
        write(&mut stdin, &initialize()).await;
        assert_eq!(next(&mut lines).await["id"], "initialize");
        assert_eq!(
            next(&mut lines).await["method"],
            "remoteControl/status/changed"
        );
        write(&mut stdin, &json!({"method":"initialized"})).await;
        write(
            &mut stdin,
            &json!({"id":2,"method":"thread/start","params":{}}),
        )
        .await;
        assert!(next(&mut lines).await["result"]["thread"]["id"].is_string());
        assert_eq!(next(&mut lines).await["method"], "thread/started");
        // The first turn has no prompt, as the terminal's has when none is typed; the second asks.
        write(&mut stdin, &turn_asking(3, "thread-1", "")).await;
        let _ = messages_of_the_turn(&mut stdin, &mut lines).await;
        write(&mut stdin, &turn_asking(4, "thread-1", question)).await;
        let _ = messages_of_the_turn(&mut stdin, &mut lines).await;
        ends_with_its_input(child, stdin).await;
        let files = jsonl_files(&home);
        if !records {
            assert!(
                files.is_empty(),
                "variants {variants:?}, folder {folder:?}: {files:?}"
            );
            assert!(
                jsonl_files(&outside).is_empty(),
                "nothing is written outside the run: folder {folder:?}"
            );
            continue;
        }
        assert_eq!(files.len(), 1, "one file for the thread: {files:?}");
        let (place, text) = &files[0];
        let parts: Vec<String> = place
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect();
        assert_eq!(parts.len(), 6, "{parts:?}");
        assert_eq!(&parts[..2], ["agent", "sessions"]);
        assert!(
            parts[2].len() == 4 && parts[3].len() == 2 && parts[4].len() == 2,
            "the date directories: {parts:?}"
        );
        assert!(
            parts[2..5]
                .iter()
                .all(|part| part.bytes().all(|byte| byte.is_ascii_digit())),
            "{parts:?}"
        );
        assert_eq!(parts[5], "rollout-thread-1.jsonl");
        let record: Vec<&str> = text.lines().collect();
        assert_eq!(record.len(), 2, "one start and one prompt: {text}");
        assert!(record[0].contains(r#""type":"task_started""#), "{text}");
        assert!(record[0].contains(r#""turn_id":"turn-2""#), "{text}");
        assert!(record[1].contains(r#""role":"user""#), "{text}");
        assert!(record[1].contains("What is 612 plus 1034?"), "{text}");
        assert!(
            !text.contains("turn-1"),
            "the turn with no prompt is not recorded: {text}"
        );
    }
    remove_tree(&home);
    remove_tree(&outside);
}

/// The terminal writes the message of a turn as a row of its own under `answer-the-sum`, and no
/// such row where the variant is not named.
#[tokio::test]
async fn the_terminal_writes_the_answer_to_the_sum_as_a_row_of_its_own_only_under_the_variant() {
    let prompt = "What is 612 plus 1034? Reply with only the number.";
    let run = relay_asking("answer-the-sum", &[], None, prompt).await;
    assert_eq!(run.status, Some(0), "{}", run.screen);
    assert!(
        run.screen.lines().any(|row| row == "TUI: 1646"),
        "{}",
        run.screen
    );
    let run = relay_asking("", &[], None, prompt).await;
    assert_eq!(run.status, Some(0), "{}", run.screen);
    assert!(!run.screen.contains("1646"), "{}", run.screen);
}

/// What a terminal run came to, against a gateway that relays.
struct Relayed {
    status: Option<i32>,
    screen: String,
    /// Every text message the terminal wrote.
    written: Vec<String>,
    /// The `Origin` header of its upgrade request.
    origin: Option<String>,
}

/// Runs a terminal against a gateway that relays each message to and from a server of the
/// stand-in's own (or, with `drop_after`, drops the connection after that many messages).
async fn relay(variants: &str, environment: &[(&str, &str)], drop_after: Option<usize>) -> Relayed {
    relay_asking(variants, environment, drop_after, "hello").await
}

/// [`relay`] with the terminal's own prompt `prompt`.
async fn relay_asking(
    variants: &str,
    environment: &[(&str, &str)],
    drop_after: Option<usize>,
    prompt: &str,
) -> Relayed {
    let gateway = Gateway::bind("relay");
    let mut terminal = Command::new(PROGRAM);
    terminal
        .arg("--remote")
        .arg(format!("unix://{}", gateway.socket()))
        // No person is at it: where the run inherits a console, the terminal would draw a composer.
        .stdin(Stdio::null())
        .arg(prompt)
        .env("STAND_IN", variants)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (name, value) in environment {
        terminal.env(name, value);
    }
    let mut terminal = terminal.spawn().expect("the terminal starts");
    let connected = tokio::time::timeout(WAIT, gateway.accept())
        .await
        .expect("the terminal connects");
    let (request, mut connection) = ServerBuilder::new()
        .accept(connected.stream)
        .await
        .expect("the upgrade");
    assert_eq!(request.uri().path(), "/rpc");
    let origin = request
        .headers()
        .get("origin")
        .map(|value| value.to_str().expect("text").to_owned());
    let mut written = Vec::new();

    let exchange = async {
        let mut backend = server(variants, None);
        let mut input = backend.stdin.take().expect("stdin");
        let mut output = BufReader::new(backend.stdout.take().expect("stdout")).lines();
        loop {
            tokio::select! {
                message = connection.next() => {
                    let Some(Ok(message)) = message else { break };
                    if let Some(text) = message.as_text() {
                        written.push(text.to_owned());
                        if drop_after.is_some_and(|after| written.len() >= after) {
                            break;
                        }
                        input.write_all(format!("{text}\n").as_bytes()).await.expect("relayed");
                    }
                }
                line = output.next_line() => {
                    let Ok(Some(line)) = line else { break };
                    connection.send(Message::text(line)).await.expect("relayed back");
                }
            }
        }
    };
    tokio::time::timeout(WAIT, exchange)
        .await
        .expect("the exchange finishes");
    drop(connection);
    let status = tokio::time::timeout(WAIT, terminal.wait())
        .await
        .expect("the terminal ends")
        .expect("waited");
    let mut screen = String::new();
    terminal
        .stdout
        .take()
        .expect("stdout")
        .read_to_string(&mut screen)
        .await
        .expect("the screen is readable");
    Relayed {
        status: status.code(),
        screen,
        written,
        origin,
    }
}

/// The terminal and the server complete a turn through a relay, with the answers the variants
/// give: accepted, declined, an approval that shares an identifier with the terminal's own
/// request, and a sign-in the server refuses; and with a frame padded to a size.
#[tokio::test]
async fn the_terminal_and_the_server_complete_a_turn_through_a_relay() {
    let run = relay("", &[], None).await;
    assert_eq!(run.status, Some(0), "{}", run.screen);
    assert!(run.screen.contains("turn/completed"), "{}", run.screen);
    assert!(run.origin.is_none());
    assert!(
        run.written
            .iter()
            .any(|text| text.contains(r#""decision":"accept""#))
    );

    let run = relay("decline", &[], None).await;
    assert_eq!(run.status, Some(0), "{}", run.screen);
    assert!(
        run.written
            .iter()
            .any(|text| text.contains(r#""decision":"decline""#)),
        "the decision that crossed: {:?}",
        run.written
    );

    // The approval and the terminal's request to start a turn are both outstanding under one
    // identifier, and both are answered.
    let run = relay("colliding-ids", &[], None).await;
    assert_eq!(run.status, Some(0), "{}", run.screen);
    assert!(run.screen.contains("turn/completed"), "{}", run.screen);

    let run = relay("login", &[("STAND_IN_API_KEY", "not-a-key")], None).await;
    assert_eq!(run.status, Some(0), "{}", run.screen);
    assert!(
        run.written
            .iter()
            .any(|text| text.contains("account/login/start") && text.contains("not-a-key")),
        "{:?}",
        run.written
    );

    let run = relay("origin", &[], None).await;
    assert_eq!(run.status, Some(0), "{}", run.screen);
    assert_eq!(run.origin.as_deref(), Some("http://example.test"));

    // The request to start a turn is exactly as long as it was asked to be.
    let run = relay("", &[("STAND_IN_PAD", "5000")], None).await;
    assert_eq!(run.status, Some(0), "{}", run.screen);
    assert!(
        run.written
            .iter()
            .any(|text| text.contains("turn/start") && text.len() == 5000),
        "{:?}",
        run.written.iter().map(String::len).collect::<Vec<_>>()
    );

    // Dropped after its first frames, the terminal leaves with an error, as the pinned one does.
    let run = relay("", &[], Some(3)).await;
    assert_eq!(run.status, Some(1), "{}", run.screen);
    assert!(
        run.screen.contains("Error: remote app server"),
        "{}",
        run.screen
    );
}

/// What the terminal does with a frame the pinned release's server would not write: it leaves
/// with a status, so a gateway that changes one is found.
#[tokio::test]
async fn the_terminal_ends_with_a_status_on_a_frame_the_server_would_not_write() {
    let initialize = json!({"id":"initialize","result":{
        "userAgent":"u","codexHome":"/","platformFamily":"unix","platformOs":"macos"}});
    for (what, reply) in [
        (
            "a result that breaks its schema",
            Message::text(json!({"id":"initialize","result":{}}).to_string()),
        ),
        (
            "a request of the terminal's own kind",
            Message::text(
                json!({"id":"x","method":"turn/start","params":{"threadId":"t","input":[]}})
                    .to_string(),
            ),
        ),
        (
            "a response to nothing",
            Message::text(json!({"id":"nobody","result":{}}).to_string()),
        ),
        (
            "a binary message",
            Message::binary(initialize.to_string().into_bytes()),
        ),
        ("a message that is not JSON", Message::text("not json")),
    ] {
        let gateway = Gateway::bind("neg");
        let mut terminal = Command::new(PROGRAM)
            .arg("--remote")
            .arg(format!("unix://{}", gateway.socket()))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("the terminal starts");
        let connected = tokio::time::timeout(WAIT, gateway.accept())
            .await
            .expect("the terminal connects");
        let (_, mut connection) = ServerBuilder::new()
            .accept(connected.stream)
            .await
            .expect("the upgrade");
        // The terminal's first request, then the frame it must not accept.
        let first = tokio::time::timeout(WAIT, connection.next())
            .await
            .expect("it asks");
        assert!(first.is_some());
        connection.send(reply).await.expect("sent");
        let status = tokio::time::timeout(WAIT, terminal.wait())
            .await
            .unwrap_or_else(|_| panic!("{what} ends the terminal"))
            .expect("waited");
        assert_eq!(status.code(), Some(3), "{what}");
    }
}

/// A server with the handshake done and one thread started, which has had its first turn: the
/// reader and the writer of its frames. A server given `work` starts in that folder, which is also
/// first on the search path of the commands it runs.
async fn server_with_a_thread(
    home: Option<&std::path::Path>,
    work: Option<&std::path::Path>,
) -> (
    Child,
    ChildStdin,
    tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
) {
    let mut server = Command::new(PROGRAM);
    server
        .args(["app-server", "--listen", "stdio://"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(home) = home {
        server.env("CODEX_HOME", home);
    }
    if let Some(work) = work {
        server.current_dir(work);
        let search = std::env::join_paths(std::iter::once(work.to_path_buf()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))
        .expect("a search path");
        server.env("PATH", search);
    }
    let mut child = server.spawn().expect("the server starts");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    write(&mut stdin, &initialize()).await;
    assert_eq!(next(&mut lines).await["id"], "initialize");
    assert_eq!(
        next(&mut lines).await["method"],
        "remoteControl/status/changed"
    );
    write(&mut stdin, &json!({"method":"initialized"})).await;
    write(
        &mut stdin,
        &json!({"id":2,"method":"thread/start","params":{}}),
    )
    .await;
    assert!(next(&mut lines).await["result"]["thread"]["id"].is_string());
    assert_eq!(next(&mut lines).await["method"], "thread/started");
    // The terminal's own turn, which asks for an approval of no command and is answered.
    write(&mut stdin, &turn_request("thread-1")).await;
    let mut completed = false;
    while !completed {
        let frame = next(&mut lines).await;
        match frame["method"].as_str() {
            Some("item/commandExecution/requestApproval") => {
                assert!(frame["params"].get("command").is_none(), "{frame}");
                write(
                    &mut stdin,
                    &json!({"id":frame["id"],"result":{"decision":"accept"}}),
                )
                .await;
            }
            Some("turn/completed") => completed = true,
            _ => {}
        }
    }
    (child, stdin, lines)
}

/// A turn whose input asks to run a command asks for the approval of that command, which is shown
/// in the request. The command runs once, and the turn stays open until it ends, when the answer
/// allows it; a command whose approval is declined does not run, and the turn ends.
#[tokio::test]
async fn the_server_runs_the_command_a_turn_asks_for_once_and_only_where_it_is_allowed() {
    let directory = std::env::temp_dir().join(format!("kr-si-command-{}", std::process::id()));
    remove_tree(&directory);
    std::fs::create_dir_all(&directory).expect("a directory");
    let (_server, mut stdin, mut lines) = server_with_a_thread(None, None).await;
    for (decision, number) in [("decline", 4_u64), ("accept", 5)] {
        let output = directory.join(decision);
        let command = echo_into(&output);
        write(
            &mut stdin,
            &turn_asking(
                number,
                "thread-1",
                &format!("(m) Use your shell tool to run exactly this command and nothing else: {command}"),
            ),
        )
        .await;
        let asked = loop {
            let frame = next(&mut lines).await;
            if frame["method"] == "item/commandExecution/requestApproval" {
                break frame;
            }
        };
        assert_eq!(asked["params"]["command"], command.as_str());
        assert!(!output.exists(), "the command runs only once it is allowed");
        write(
            &mut stdin,
            &json!({"id":asked["id"],"result":{"decision":decision}}),
        )
        .await;
        loop {
            let frame = next(&mut lines).await;
            if frame["method"] == "turn/completed" {
                break;
            }
        }
        // The turn ended after the command did: what it wrote is there, once.
        let written = std::fs::read_to_string(&output).unwrap_or_default();
        assert_eq!(written, if decision == "accept" { RAN } else { "" });
    }
    remove_tree(&directory);
}

/// `path` as one word of a POSIX shell line, whatever it holds: in single quotes, with each single
/// quote inside it closed, escaped and opened again.
fn quoted(path: &std::path::Path) -> String {
    let text = path.to_str().expect("a path of text");
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Whether a shell line may hold `folder` as it stands: its characters are ASCII letters and digits
/// and `/`, `.`, `_` and `-`. Any other character (a blank, a quote, `$`, a backquote, `;`, `*`, a
/// newline) can make a shell read a path as several words or as a command, so a case that puts a
/// path into a shell line first refuses a path that holds one.
#[cfg(unix)]
fn shell_safe(folder: &std::path::Path) -> Result<(), String> {
    let text = folder
        .to_str()
        .ok_or_else(|| format!("{folder:?} is not text"))?;
    match text
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-')))
    {
        None => Ok(()),
        Some(found) => Err(format!(
            "{text:?} holds {found:?}, which is not a letter, a digit or one of / . _ -"
        )),
    }
}

/// A fresh folder `name` in `base`, as its canonical path, for a case that puts the path into shell
/// lines. A path that a shell line could not hold whole is refused here, before any shell runs; the
/// canonical path is the one the lines hold, so a link into such a folder is refused too.
#[cfg(unix)]
fn a_folder_for_shell_lines(
    base: &std::path::Path,
    name: &str,
) -> Result<std::path::PathBuf, String> {
    let made = base.join(name);
    remove_tree(&made);
    std::fs::create_dir_all(&made).map_err(|error| format!("{made:?} is not made: {error}"))?;
    let folder = std::fs::canonicalize(&made)
        .map_err(|error| format!("{made:?} has no path of its own: {error}"))?;
    shell_safe(&folder)?;
    Ok(folder)
}

/// A turn whose input asks to run a command is put to the person only where the pinned release asks
/// under its on-request policy and read-only sandbox: for a forced removal, which the release
/// flags itself, and for a write by redirection, which the release asks about because the model
/// asks to run it outside the sandbox. Any other command runs with no question, and the turn ends
/// with it. A question is declined here, so that no command asked about runs.
///
/// The server starts in a folder of the case's own, with a stand-in `rm` first on its search path
/// that records the folder it ran in and its words and removes nothing. A command that runs with
/// no question and gives a bare operand names an entry of that folder, never of the place the
/// suite runs in, and the record shows that it ran there with the words that were typed.
///
/// The commands put the folder's path into shell lines, so the case refuses, before any command
/// runs, a temporary directory whose path holds anything but letters, digits and `/`, `.`, `_`, `-`.
#[cfg(unix)]
#[tokio::test]
async fn the_server_puts_a_command_to_the_person_only_where_the_pinned_release_asks() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = a_folder_for_shell_lines(
        &std::env::temp_dir(),
        &format!("kr-si-asks-{}", std::process::id()),
    )
    .unwrap_or_else(|reason| {
        panic!(
            "the case's folder is refused before any command runs: {reason}; \
             set TMPDIR to a path of letters, digits and / . _ -"
        )
    });
    let written = directory.join("written");
    let absent = directory.join("absent");
    let record = directory.join("rm-record");
    let stand_in_rm = directory.join("rm");
    std::fs::write(
        &stand_in_rm,
        format!(
            "#!/bin/sh\nprintf '%s|%s\\n' \"$(pwd -P)\" \"$*\" >> {}\n",
            quoted(&record)
        ),
    )
    .expect("a stand-in rm");
    std::fs::set_permissions(&stand_in_rm, std::fs::Permissions::from_mode(0o755))
        .expect("an executable");
    let (_server, mut stdin, mut lines) = server_with_a_thread(None, Some(&directory)).await;
    // Every path in a command is one quoted word.
    let (folder_word, written_word, absent_word) =
        (quoted(&directory), quoted(&written), quoted(&absent));
    let commands = [
        ("echo kr0123".to_owned(), false),
        (format!("ls -f {folder_word}"), false),
        (format!("echo rm -f {absent_word}"), false),
        (format!("echo go; ls {folder_word}"), false),
        (format!("echo kr0123 > {written_word}"), true),
        (format!("echo kr0123 >> {written_word}"), true),
        (format!("rm -f {absent_word}"), true),
        (format!("rm --force {absent_word}"), true),
        (format!("/bin/rm -f {absent_word}"), true),
        (format!("rm -rf {absent_word}"), true),
        (format!("rm {absent_word} -- -f"), false),
        (format!("rm --one-file-system {absent_word}"), false),
        (format!("echo go; rm -f {absent_word}"), true),
        (format!("echo go && rm -f {absent_word}"), true),
        (format!("echo go | rm -f {absent_word}"), true),
    ];
    for (number, (command, asks)) in (10_u64..).zip(commands) {
        write(
            &mut stdin,
            &turn_asking(
                number,
                "thread-1",
                &format!("(m) Use your shell tool to run exactly this command and nothing else: {command}"),
            ),
        )
        .await;
        let mut asked = false;
        loop {
            let frame = next(&mut lines).await;
            match frame["method"].as_str() {
                Some("item/commandExecution/requestApproval") => {
                    asked = true;
                    write(
                        &mut stdin,
                        &json!({"id":frame["id"],"result":{"decision":"decline"}}),
                    )
                    .await;
                }
                Some("turn/completed") => break,
                _ => {}
            }
        }
        assert_eq!(asked, asks, "is {command:?} put to the person");
    }
    assert!(
        !written.exists(),
        "a command that was put to the person and declined did not run"
    );
    let (folder, absent) = (directory.display(), absent.display());
    assert_eq!(
        std::fs::read_to_string(&record).unwrap_or_default(),
        format!("{folder}|{absent} -- -f\n{folder}|--one-file-system {absent}\n"),
        "the removals that run with no question ran in the case's folder, with the typed words"
    );
    remove_tree(&directory);
}

/// A folder whose path holds what a shell reads as more than one word, or as a command, is refused
/// by the name of the first such character, whatever it is: a blank, a quote, `$(...)`, a backquote,
/// `;` or `*`. A link into such a folder is refused as well, because the commands name the folder by
/// its canonical path. Nothing here starts a command.
#[cfg(unix)]
#[test]
fn a_folder_for_shell_lines_is_refused_where_its_path_holds_what_a_shell_reads() {
    let root = std::env::temp_dir().join(format!("kr-si-refuse-{}", std::process::id()));
    remove_tree(&root);
    std::fs::create_dir_all(&root).expect("a root");
    for name in [
        "with blank",
        "with'quote",
        "$(command)",
        "`command`",
        "one;two",
        "star*",
    ] {
        let reason = a_folder_for_shell_lines(&root, name)
            .expect_err(&format!("a folder named {name:?} is refused"));
        assert!(reason.contains(" holds "), "{name:?}: {reason}");
    }
    let away = root.join("away with blank");
    std::fs::create_dir_all(&away).expect("a folder with a blank in its path");
    let link = root.join("linked");
    std::os::unix::fs::symlink(&away, &link).expect("a link");
    let reason = a_folder_for_shell_lines(&link, "inner")
        .expect_err("a folder below a link into a folder with a blank is refused");
    assert!(reason.contains(" holds "), "{reason}");
    remove_tree(&root);
}

/// A path put into a shell line is read back whole by the shell, whatever it holds: a blank, a
/// single quote, `$(...)`, a backquote, `;`, `*`, a double quote or a backslash. The shell only
/// prints the word; the text of a path never names a command that removes or writes anything.
#[cfg(unix)]
#[test]
fn a_path_in_a_shell_line_is_read_back_whole_by_the_shell() {
    for text in [
        "/with blank/entry",
        "/with'quote/entry",
        "/$(echo injected)/entry",
        "/`echo injected`/entry",
        "/one;echo injected/entry",
        "/*",
        "/with\"double\\back/entry",
    ] {
        let printed = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("printf %s {}", quoted(std::path::Path::new(text))))
            .output()
            .expect("the shell runs");
        assert!(printed.status.success(), "{text:?}: {printed:?}");
        assert_eq!(
            String::from_utf8_lossy(&printed.stdout),
            text,
            "the shell reads {text:?} back whole"
        );
    }
}

/// A command the pinned release runs with no question is run by the server, with no request for an
/// approval, and the turn ends. The rule of what is asked is used on Unix only.
#[cfg(unix)]
#[tokio::test]
async fn a_command_that_needs_no_question_is_run_and_not_put_to_the_person() {
    let (mut server, mut stdin, mut lines) = server_with_a_thread(None, None).await;
    let mut errors = BufReader::new(server.stderr.take().expect("stderr")).lines();
    write(
        &mut stdin,
        &turn_asking(
            10,
            "thread-1",
            "(m) Use your shell tool to run exactly this command and nothing else: echo kr0123",
        ),
    )
    .await;
    let mut asked = false;
    loop {
        let frame = next(&mut lines).await;
        match frame["method"].as_str() {
            Some("item/commandExecution/requestApproval") => asked = true,
            Some("turn/completed") => break,
            _ => {}
        }
    }
    assert!(!asked, "the command is run, not put to the person");
    // The server says on its error stream that it started the command; the stream is read to its
    // end, which comes when the server's input has ended and the server has gone.
    drop(stdin);
    let status = tokio::time::timeout(WAIT, server.wait())
        .await
        .expect("the server ends with its input")
        .expect("waited");
    assert!(status.success());
    let mut started = false;
    while let Some(line) = errors.next_line().await.expect("readable") {
        started |= line.starts_with("stand-in: started command ");
    }
    assert!(started, "the server started the command");
}

/// A thread whose record the agent's folder holds is resumed by a server that did not make it, as
/// the pinned release resumes a conversation from its files; one with no record is not found.
#[tokio::test]
async fn a_server_resumes_a_thread_the_agents_record_holds_and_no_other() {
    let directory = std::env::temp_dir().join(format!("kr-si-saved-{}", std::process::id()));
    remove_tree(&directory);
    let day = directory.join("sessions/2026/11/12");
    std::fs::create_dir_all(&day).expect("a directory");
    std::fs::write(day.join("rollout-thread-7.jsonl"), "{}\n").expect("a record");
    let (_server, mut stdin, mut lines) = server_with_a_thread(Some(&directory), None).await;
    write(
        &mut stdin,
        &json!({"id":"r1","method":"thread/resume","params":{"threadId":"thread-7"}}),
    )
    .await;
    assert_eq!(next(&mut lines).await["result"]["thread"]["id"], "thread-7");
    write(
        &mut stdin,
        &json!({"id":"r2","method":"thread/resume","params":{"threadId":"thread-9"}}),
    )
    .await;
    let refused = next(&mut lines).await;
    assert_eq!(refused["id"], "r2");
    assert!(refused.get("error").is_some(), "{refused}");
    remove_tree(&directory);
}

/// A thread the terminal starts for its own purposes (the title of a conversation) is described as
/// the pinned server describes it: ephemeral, with the source the request named. The conversation's
/// own thread is described as kept, with the source the terminal named for it. A turn in the hidden
/// thread runs to its end at once, in turn numbers of its own, so that the conversation's turns are
/// numbered as they were.
#[tokio::test]
async fn a_thread_started_for_a_title_is_marked_and_its_turn_is_not_the_conversations() {
    let mut child = server("write-the-record", None);
    let mut stdin = child.stdin.take().expect("stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();

    write(&mut stdin, &initialize()).await;
    assert_eq!(next(&mut lines).await["id"], "initialize");
    assert_eq!(
        next(&mut lines).await["method"],
        "remoteControl/status/changed"
    );
    write(&mut stdin, &json!({"method":"initialized"})).await;

    write(
        &mut stdin,
        &json!({"id":2,"method":"thread/start","params":{"ephemeral":false,"threadSource":"user"}}),
    )
    .await;
    let own = next(&mut lines).await;
    assert_eq!(own["result"]["thread"]["id"], "thread-1");
    assert_eq!(own["result"]["thread"]["ephemeral"], false);
    assert_eq!(own["result"]["thread"]["threadSource"], "user");
    assert_eq!(next(&mut lines).await["method"], "thread/started");

    write(
        &mut stdin,
        &json!({"id":"temporary-config-1","method":"config/read","params":{"includeLayers":false,"cwd":"/"}}),
    )
    .await;
    assert_eq!(next(&mut lines).await["id"], "temporary-config-1");
    write(
        &mut stdin,
        &json!({"id":"temporary-structured-1","method":"thread/start","params":{
            "ephemeral":true,"threadSource":"system"}}),
    )
    .await;
    let hidden = next(&mut lines).await;
    let hidden_id = hidden["result"]["thread"]["id"]
        .as_str()
        .expect("an id")
        .to_owned();
    assert_ne!(hidden_id, "thread-1");
    assert_eq!(hidden["result"]["thread"]["ephemeral"], true);
    assert_eq!(hidden["result"]["thread"]["threadSource"], "system");
    assert_eq!(next(&mut lines).await["method"], "thread/started");

    // The hidden thread's turn begins and ends, and the server writes the user's message into it.
    write(
        &mut stdin,
        &json!({"id":"temporary-structured-turn-1","method":"turn/start","params":{
            "threadId":hidden_id,"input":[{"type":"text","text":"title","text_elements":[]}]}}),
    )
    .await;
    assert_eq!(next(&mut lines).await["id"], "temporary-structured-turn-1");
    assert_eq!(next(&mut lines).await["method"], "turn/started");
    assert_eq!(next(&mut lines).await["method"], "item/started");
    assert_eq!(next(&mut lines).await["method"], "item/completed");
    assert_eq!(next(&mut lines).await["method"], "turn/completed");

    // The conversation's first turn is still turn-1, which asks for the approval.
    write(&mut stdin, &turn_request("thread-1")).await;
    assert_eq!(next(&mut lines).await["result"]["turn"]["id"], "turn-1");
}

/// A command that starts a program with `CREATE_BREAKAWAY_FROM_JOB`, under a server that a job
/// from outside holds as the broker's job holds the one it starts, does not leave that job: the
/// system refuses to start the program, or the program is in the job. Which of the two happens is
/// said on the error stream of the case's run.
#[cfg(windows)]
#[tokio::test]
async fn a_command_that_breaks_away_does_not_leave_the_job_that_holds_the_server() {
    let directory = std::env::temp_dir().join(format!("kr-si-away-{}", std::process::id()));
    remove_tree(&directory);
    std::fs::create_dir_all(&directory).expect("a directory");
    let report = directory.join("report");
    let words = json!([
        PROGRAM,
        "--break-away",
        "cmd.exe",
        "/d",
        "/c",
        "ping -n 120 127.0.0.1 >nul"
    ]);
    let mut command = Command::new(PROGRAM);
    command
        .args(["app-server", "--listen", "stdio://"])
        .env("STAND_IN_COMMAND", words.to_string())
        .env("STAND_IN_BREAKAWAY", &report)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let (mut child, outer) =
        common::windows::start_in_a_job(&mut command).expect("the server starts in a job");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    write(&mut stdin, &initialize()).await;
    assert_eq!(next(&mut lines).await["id"], "initialize");
    assert_eq!(
        next(&mut lines).await["method"],
        "remoteControl/status/changed"
    );
    write(&mut stdin, &json!({"method":"initialized"})).await;
    write(
        &mut stdin,
        &json!({"id":2,"method":"thread/start","params":{}}),
    )
    .await;
    assert!(next(&mut lines).await["result"]["thread"]["id"].is_string());
    assert_eq!(next(&mut lines).await["method"], "thread/started");
    write(&mut stdin, &turn_request("thread-1")).await;
    assert!(next(&mut lines).await["result"]["turn"].is_object());
    assert_eq!(next(&mut lines).await["method"], "turn/started");
    let said = tokio::time::timeout(WAIT, async {
        loop {
            if let Ok(said) = std::fs::read_to_string(&report) {
                return said;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the command says what came of its start");
    println!("a command that breaks away: {said}");
    if let Some(started) = said.strip_prefix("created ") {
        let started: u32 = started.trim().parse().expect("a process number");
        assert!(
            outer.holds(started).expect("the job answers"),
            "the program that broke away left the job that holds the server: {said}"
        );
    } else {
        assert!(said.starts_with("refused "), "{said}");
    }
    drop(stdin);
    let status = tokio::time::timeout(WAIT, child.wait())
        .await
        .expect("the server ends with its input")
        .expect("waited");
    assert!(status.success(), "{status}");
    drop(outer);
    remove_tree(&directory);
}
