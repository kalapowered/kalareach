// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A real `kr main` and a phone made of `kr-net`, over a relay and a pairing server on this
//! computer: what a phone can do, and who can't get in.

mod machine;
mod port;

use kr_net::iroh::endpoint::{Connection, RecvStream, SendStream};
use kr_net::iroh::{Endpoint, EndpointId, SecretKey};
use kr_net::{About, Frames, PairError, closed_with, send, send_term};
use kr_wire::term::Term;
use kr_wire::{
    Answer, Call, Door, Event, Got, Hello, Open, Opened, Removal, Request, TermSize, Why, closed,
};
use machine::{Machine, SOON, Socket, read, write};
use serde_json::json;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;

struct Phone {
    endpoint: Endpoint,
    machine: EndpointId,
    pairing: String,
}

impl Phone {
    async fn endpoint() -> Endpoint {
        kr_net::testing::local();
        kr_net::endpoint(SecretKey::generate(), &[]).await.unwrap()
    }

    async fn pair(endpoint: Endpoint, machine: &Machine) -> Phone {
        let (mut socket, code) = machine.show_code();
        let about = About { name: "Riley's iPhone".into(), system: "iOS 27.2".into() };
        let paired = timeout(SOON, kr_net::pair(&endpoint, &code, &about, |_| {}, |_| true))
            .await
            .unwrap()
            .unwrap();
        loop {
            let news = read(&mut socket).expect("news that it paired")["news"].clone();
            if news["news"] == "paired" {
                assert_eq!(news["name"], "Riley's iPhone");
                break;
            }
        }
        let phone = Phone { endpoint, machine: paired.machine, pairing: paired.pairing };
        phone.settle().await;
        phone
    }

    /// A Mac takes direct paths a few seconds after its first phone is paired, which cuts what is
    /// connected once. A test goes on after that. For a later phone nothing comes.
    async fn settle(&self) {
        if cfg!(target_os = "macos") {
            let control = self.control().await;
            let _ = timeout(std::time::Duration::from_secs(6), control.connection.closed()).await;
        }
    }

    async fn connect(&self) -> Connection {
        let address = kr_net::address(self.machine);
        timeout(SOON, self.endpoint.connect(address, kr_wire::ALPN)).await.unwrap().unwrap()
    }

    /// A connection with a control stream, and its welcome.
    async fn control(&self) -> Control {
        let connection = self.connect().await;
        let (mut to, from) = connection.open_bi().await.unwrap();
        let hello = Hello {
            wire: kr_wire::WIRE,
            app: "test".into(),
            name: "Riley's iPhone".into(),
            system: "iOS 27.2".into(),
        };
        send(&mut to, &Open::Control { hello }).await.unwrap();
        let mut from = Frames::new(from);
        let welcome: Event = timeout(SOON, from.next()).await.unwrap().unwrap().unwrap();
        let Event::Welcome { pairing, machine, asks, .. } = welcome else {
            panic!("no welcome: {welcome:?}")
        };
        assert_eq!(pairing, self.pairing);
        assert_eq!(machine.id, self.machine.to_string());
        let asks = asks.into_iter().map(|ask| ask.id).collect();
        Control { connection, to, from, id: 0, name: machine.name, asks }
    }

    /// The stream of a request that isn't the control stream, and the machine's answer.
    async fn open(connection: &Connection, open: Open) -> (SendStream, Frames, Opened) {
        let (mut to, from) = connection.open_bi().await.unwrap();
        send(&mut to, &open).await.unwrap();
        let mut from = Frames::new(from);
        let opened = timeout(SOON, from.next()).await.unwrap().unwrap().unwrap();
        (to, from, opened)
    }
}

struct Control {
    connection: Connection,
    to: SendStream,
    from: Frames,
    id: u64,
    name: String,
    /// The questions that waited as it came.
    asks: Vec<String>,
}

impl Control {
    async fn call(&mut self, key: Option<&str>, call: Call) -> Got {
        self.ask(key, None, call).await;
        self.reply().await
    }

    async fn ask(&mut self, key: Option<&str>, within: Option<u32>, call: Call) {
        self.id += 1;
        let request = Request { id: self.id, key: key.map(str::to_owned), within, call };
        send(&mut self.to, &request).await.unwrap();
    }

    /// The reply to what was asked last.
    async fn reply(&mut self) -> Got {
        loop {
            let event = timeout(SOON, self.from.next()).await.unwrap().unwrap().unwrap();
            if let Event::Reply { id, got } = event
                && id == self.id
            {
                return got;
            }
        }
    }

    /// Waits until the machine says this.
    #[cfg(unix)]
    async fn hear(&mut self, wanted: impl Fn(&Event) -> bool) {
        while !wanted(&timeout(SOON, self.from.next()).await.unwrap().unwrap().unwrap()) {}
    }

    async fn start_session(&mut self, machine: &mut Machine) -> String {
        let folder = Some(machine.home.to_string_lossy().into_owned());
        let call = Call::Start { app: None, folder, window: false };
        let Got::Started { session } = self.call(Some("start"), call).await else {
            panic!("no session started")
        };
        machine.sessions.push(session.clone());
        session
    }
}

/// Why the machine closed the connection.
async fn closed_why(connection: &Connection) -> Option<u32> {
    closed_with(&timeout(SOON, connection.closed()).await.unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn only_paired_phones_get_in_until_removed() {
    let machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    assert!(matches!(control.call(None, Call::Ping).await, Got::Done));

    let stranger =
        Phone { endpoint: Phone::endpoint().await, machine: phone.machine, pairing: String::new() };
    assert_eq!(closed_why(&stranger.connect().await).await, Some(closed::NOT_PAIRED));

    // Removing closes at once, and the phone is as much a stranger as any.
    machine.remove(&phone.pairing);
    assert_eq!(closed_why(&control.connection).await, Some(closed::NOT_PAIRED));
    assert_eq!(closed_why(&phone.connect().await).await, Some(closed::NOT_PAIRED));

    // Pairing again works the first time, and a removal of the old pairing does nothing to it.
    let old = phone.pairing;
    let phone = Phone::pair(phone.endpoint, &machine).await;
    assert_ne!(phone.pairing, old);
    let mut control = phone.control().await;
    let leave = Call::Leave { pairing: old };
    assert!(matches!(control.call(Some("late"), leave).await, Got::Done));
    let mut control = phone.control().await;
    let Got::Phones { phones } = control.call(None, Call::Phones).await else { panic!() };
    assert_eq!(phones.len(), 1);
    assert!(phones[0].this && phones[0].here);

    // A phone that removes itself hears that it is done, and then the connection goes.
    let leave = Call::Leave { pairing: phone.pairing.clone() };
    assert!(matches!(control.call(None, leave).await, Got::Done));
    assert_eq!(closed_why(&control.connection).await, Some(closed::NOT_PAIRED));
    assert_eq!(closed_why(&phone.connect().await).await, Some(closed::NOT_PAIRED));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_removed_while_it_was_away_still_hears_of_it() {
    // Longer than kr listens once nobody is left to come.
    const LONG: Duration = Duration::from_secs(14);
    let mut machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    phone.control().await.connection.close(0u32.into(), b"");
    machine.remove(&phone.pairing);
    machine.restart();
    tokio::time::sleep(LONG).await;
    assert_eq!(closed_why(&phone.connect().await).await, Some(closed::NOT_PAIRED));

    // It has heard, so kr listens no longer. The same for one that was there when it was removed.
    let falls_silent = async |phone: &Phone| {
        let since = Instant::now();
        loop {
            tokio::time::sleep(LONG).await;
            let dial = phone.endpoint.connect(kr_net::address(phone.machine), kr_wire::ALPN);
            match timeout(Duration::from_secs(5), dial).await {
                Ok(Ok(_)) => assert!(since.elapsed() < 5 * LONG, "kr still listens"),
                _ => return,
            }
        }
    };
    falls_silent(&phone).await;

    let phone = Phone::pair(phone.endpoint, &machine).await;
    let control = phone.control().await;
    machine.remove(&phone.pairing);
    assert_eq!(closed_why(&control.connection).await, Some(closed::NOT_PAIRED));
    // The code it came with would have kr listen for some minutes more. A restart forgets it, once
    // kr has noted that the phone heard.
    tokio::time::sleep(LONG / 2).await;
    machine.restart();
    falls_silent(&phone).await;
}

/// A removal as a phone signs one, naming the pairing or not.
fn removal(by: &Phone, of: &Phone, made: u64, named: bool) -> Call {
    let (account, signer, sig) = (String::new(), String::new(), String::new());
    let removed = of.endpoint.id().to_string();
    let door = Door { computer: of.machine.to_string(), pairing: of.pairing.clone() };
    let at = named.then(|| vec![door]);
    let removal =
        Removal { account, removed, made, signer, sig, at, by: None, earlier: Vec::new() };
    let signed = kr_net::sign_removal(by.endpoint.secret_key(), removal).unwrap();
    Call::Forget { removal: Box::new(signed) }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_that_seems_older_than_the_pairing_is_not_called_done() {
    let machine = Machine::start();
    let stays = Phone::pair(Phone::endpoint().await, &machine).await;
    let lost = Phone::pair(Phone::endpoint().await, &machine).await;
    // Made now, but an hour before the pairing as a computer sees it whose clock is ahead.
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    let made = now - 3_600_000;
    let mut control = stays.control().await;
    let got = control.call(Some("1"), removal(&stays, &lost, made, false)).await;
    assert!(matches!(got, Got::No { .. }), "{got:?}");
    assert!(matches!(lost.control().await.call(None, Call::Ping).await, Got::Done));

    // One that names a pairing from before doesn't undo the one that a person made since.
    let late = removal(&stays, &lost, now, true);
    let lost = Phone::pair(lost.endpoint, &machine).await;
    let got = control.call(Some("2"), late).await;
    let again = matches!(&got, Got::No { failure } if failure.why == Why::AddedAgain);
    assert!(again, "{got:?}");
    assert!(matches!(lost.control().await.call(None, Call::Ping).await, Got::Done));

    // Where the removal names the pairing that is in, no clock is asked.
    let got = control.call(Some("3"), removal(&stays, &lost, made, true)).await;
    assert!(matches!(got, Got::Done), "{got:?}");
    assert_eq!(closed_why(&lost.connect().await).await, Some(closed::NOT_PAIRED));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_of_any_size_is_taken_by_nobody_and_shuts_no_phone_out() {
    let mut machine = Machine::start();
    let stays = Phone::pair(Phone::endpoint().await, &machine).await;
    let other = Phone::pair(Phone::endpoint().await, &machine).await;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    // Signed, and padded where the signature doesn't look.
    let mut padded = removal(&stays, &other, now, true);
    let Call::Forget { removal: inside } = &mut padded else { unreachable!() };
    let filler = Door { computer: "x".repeat(20_000), pairing: String::new() };
    inside.at.get_or_insert_default().push(filler);
    let got = stays.control().await.call(Some("1"), padded).await;
    assert!(matches!(got, Got::No { .. }), "{got:?}");
    other.control().await;

    // A list that took such removals in before still lets its phones in.
    let Call::Forget { removal: mut huge } = removal(&stays, &other, now, true) else {
        unreachable!()
    };
    let filler = Door { computer: "x".repeat(3_000_000), pairing: String::new() };
    huge.at.get_or_insert_default().push(filler);
    let huge = serde_json::to_value(&huge).unwrap();
    machine.restart_after(move |home| {
        let file = home.join(".kalareach").join("phones.json");
        let json = std::fs::read_to_string(&file).unwrap();
        let mut list: serde_json::Value = serde_json::from_str(json.trim_end()).unwrap();
        list["removals"] = serde_json::json!([huge, huge, huge]);
        std::fs::write(&file, list.to_string()).unwrap();
    });
    stays.control().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_from_a_phone_that_was_removed_counts_for_nothing_when_passed_on() {
    let machine = Machine::start();
    let stays = Phone::pair(Phone::endpoint().await, &machine).await;
    let lost = Phone::pair(Phone::endpoint().await, &machine).await;
    let other = Phone::pair(Phone::endpoint().await, &machine).await;
    machine.remove(&lost.pairing);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    // What the lost phone signed, signed again by a phone that is in, which says whose it was.
    let mut passed = removal(&stays, &other, now, true);
    let Call::Forget { removal: inside } = &mut passed else { unreachable!() };
    inside.earlier = vec![lost.endpoint.id().to_string()];
    let mut control = stays.control().await;
    let got = control.call(Some("1"), passed).await;
    let kept = matches!(&got, Got::No { failure } if failure.why == Why::AddedAgain);
    assert!(kept, "{got:?}");
    other.control().await;
    // The same removal as that phone's own is taken.
    let got = control.call(Some("2"), removal(&stays, &other, now, true)).await;
    assert!(matches!(got, Got::Done), "{got:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_that_was_removed_and_paired_again_has_a_say_for_what_it_signs_from_then_on() {
    let machine = Machine::start();
    let lost = Phone::pair(Phone::endpoint().await, &machine).await;
    let other = Phone::pair(Phone::endpoint().await, &machine).await;
    let before = lost.pairing.clone();
    machine.remove(&lost.pairing);
    let now = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    let meanwhile = now();
    tokio::time::sleep(Duration::from_millis(5)).await;
    let lost = Phone::pair(lost.endpoint, &machine).await;
    let mut control = lost.control().await;
    // Signed while it was removed.
    let got = control.call(Some("1"), removal(&lost, &other, meanwhile, true)).await;
    let kept = matches!(&got, Got::No { failure } if failure.why == Why::AddedAgain);
    assert!(kept, "{got:?}");
    other.control().await;
    // Signed under the pairing from before, which is over: not taken, and not called done.
    let Call::Forget { removal: mut stale } = removal(&lost, &other, now(), true) else {
        unreachable!()
    };
    stale.by = Some(vec![Door { computer: other.machine.to_string(), pairing: before }]);
    let got = control.call(Some("3"), Call::Forget { removal: stale }).await;
    let kept = matches!(&got, Got::No { failure } if failure.why == Why::AddedAgain);
    assert!(kept, "{got:?}");
    other.control().await;
    // Signed since.
    tokio::time::sleep(Duration::from_millis(5)).await;
    let got = control.call(Some("2"), removal(&lost, &other, now(), true)).await;
    assert!(matches!(got, Got::Done), "{got:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_used_code_is_told_to_the_next_phone_and_to_the_person() {
    let machine = Machine::start();
    let (_socket, code) = machine.show_code();
    let about = About { name: "Riley's iPhone".into(), system: "iOS 27.2".into() };
    let first = Phone::endpoint().await;
    let paired = kr_net::pair(&first, &code, &about, |_| {}, |_| true);
    let paired = timeout(SOON, paired).await.unwrap().unwrap();
    assert!(machine.status()["tried"].is_null());

    let second = Phone::endpoint().await;
    let got = kr_net::pair(&second, &code, &about, |_| {}, |_| true);
    assert_eq!(timeout(SOON, got).await.unwrap().err(), Some(PairError::Used));
    // The phone hears first: the machine writes it down when the phone has gone.
    let start = std::time::Instant::now();
    while machine.status()["tried"].is_null() {
        assert!(start.elapsed() < SOON, "kr status doesn't say that the code was tried");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // Also once no phone is paired any more, for as long as our server leads here with the code.
    let first = Phone { endpoint: first, machine: paired.machine, pairing: paired.pairing };
    first.settle().await;
    let leave = Call::Leave { pairing: first.pairing.clone() };
    assert!(matches!(first.control().await.call(None, leave).await, Got::Done));
    // A computer that nobody can want to reach stops listening after ten seconds or so.
    tokio::time::sleep(Duration::from_secs(17)).await;
    let got = kr_net::pair(&second, &code, &about, |_| {}, |_| true);
    assert_eq!(timeout(SOON, got).await.unwrap().err(), Some(PairError::Used));
}

#[tokio::test(flavor = "multi_thread")]
async fn status_says_when_phones_cannot_get_here() {
    let mut machine = Machine::start();
    Phone::pair(Phone::endpoint().await, &machine).await;
    assert_eq!(machine.status()["reach"]["state"], "ok");

    // Where nothing listens.
    machine.restart_with("KR_TEST_RELAY", "http://127.0.0.1:9");
    let start = std::time::Instant::now();
    while machine.status()["reach"]["state"] != "no_relay" {
        assert!(start.elapsed() < SOON, "it still says {}", machine.status()["reach"]);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_with_a_key_is_done_once_also_after_a_restart() {
    let mut machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    let rename = |name: &str| Call::Rename { name: name.to_owned() };
    assert!(matches!(control.call(Some("k1"), rename("One")).await, Got::Done));
    assert!(matches!(control.call(None, rename("Two")).await, Got::Done));
    assert!(matches!(control.call(Some("k1"), rename("One")).await, Got::Done));
    assert_eq!(phone.control().await.name, "Two");

    machine.restart();
    assert_eq!(closed_why(&control.connection).await, Some(closed::RESTARTING));
    let mut control = phone.control().await;
    assert!(matches!(control.call(Some("k1"), rename("One")).await, Got::Done));
    assert_eq!(phone.control().await.name, "Two");
}

/// What `kr hook` says for Claude Code, also when it has to connect again.
fn hook(machine: &Machine, session: &str, id: &str) -> Socket {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    let event = json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash",
        "tool_input": { "command": "touch one" }, "tool_use_id": id, "session_id": "s" });
    let about = json!({ "id": id, "name": "PermissionRequest", "pid": std::process::id(),
                        "since": since, "waits": true });
    let mut hook = machine.socket();
    let says = json!({ "to": "hook", "agent": "claude", "session": session, "id": id,
                       "event": event, "about": about });
    write(&mut hook, &says);
    hook
}

/// What the hook hears.
fn answered(hook: &mut Socket) -> String {
    let answer = read(hook).expect("an answer").to_string();
    write(hook, &json!({ "to": "printed" }));
    answer
}

/// The question that waits, or else the next one that this phone hears of.
async fn asked(control: &mut Control) -> String {
    if let Some(waits) = control.asks.pop() {
        return waits;
    }
    loop {
        let event = timeout(SOON, control.from.next()).await.unwrap().unwrap().unwrap();
        if let Event::Ask { ask } = event {
            return ask.id;
        }
    }
}

fn allow(ask: &str) -> Call {
    Call::Answer { ask: ask.into(), answer: Answer::Allow { always: None } }
}

/// An agent whose question waits over a restart asks again a moment after the new main process is
/// there. An answer that comes before it waits for that, unless the phone hangs up meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_is_there_before_its_question_is_waits_for_it() {
    let mut machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    let session = control.start_session(&mut machine).await;

    let first = hook(&machine, &session, "one");
    let ask = asked(&mut control).await;
    machine.restart();
    drop(first);
    let mut control = phone.control().await;
    control.ask(Some("allow one"), None, allow(&ask)).await;
    assert!(timeout(Duration::from_secs(1), control.reply()).await.is_err(), "it waits");
    let mut again = hook(&machine, &session, "one");
    assert!(answered(&mut again).contains(r#""behavior":"allow""#));
    assert_eq!(control.reply().await, Got::Done);

    let second = hook(&machine, &session, "two");
    let ask = asked(&mut control).await;
    machine.restart();
    drop(second);
    let mut control = phone.control().await;
    control.ask(Some("allow two"), None, allow(&ask)).await;
    assert!(timeout(Duration::from_secs(1), control.reply()).await.is_err(), "it waits");
    control.connection.close(0u32.into(), b"");
    let mut control = phone.control().await;
    let mut again = hook(&machine, &session, "two");
    let ask = asked(&mut control).await;
    let deny = Call::Answer { ask, answer: Answer::Deny { say: None } };
    control.ask(Some("deny two"), None, deny).await;
    assert!(answered(&mut again).contains(r#""behavior":"deny""#));
    assert_eq!(control.reply().await, Got::Done);
}

/// A phone takes for over what the first list after a start doesn't have, and never rings for that
/// name again. A question that comes back later has another one from then on, and only then.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_a_list_lacked_comes_back_with_another_name() {
    let mut machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    let session = control.start_session(&mut machine).await;
    let mut agent = hook(&machine, &session, "one");
    let first = asked(&mut control).await;

    // No phone was there to miss it.
    control.connection.close(0u32.into(), b"");
    machine.restart();
    drop(agent);
    tokio::time::sleep(Duration::from_secs(6)).await;
    agent = hook(&machine, &session, "one");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let mut control = phone.control().await;
    assert_eq!(asked(&mut control).await, first);

    machine.restart();
    drop(agent);
    let mut control = phone.control().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    agent = hook(&machine, &session, "one");
    let second = asked(&mut control).await;
    assert_ne!(second, first);

    tokio::time::sleep(Duration::from_secs(2)).await;
    machine.restart();
    drop(agent);
    agent = hook(&machine, &session, "one");
    let mut control = phone.control().await;
    assert_eq!(asked(&mut control).await, second);
    // Somebody may have answered it under the name that it had.
    control.ask(Some("allow"), None, allow(&first)).await;
    assert!(answered(&mut agent).contains(r#""behavior":"allow""#));
    assert_eq!(control.reply().await, Got::Done);
}

/// A command that prints `Mark-<tag>2`, which the typed line doesn't hold, and Enter.
fn mark(tag: &str) -> String {
    let line = format!("echo \"Mark-{tag}$({})\"", if cfg!(unix) { "(1+1)" } else { "1+1" });
    line + ENTER
}

const ENTER: &str = if cfg!(unix) { "\n" } else { "\r" };

/// What a terminal stream says, until the output holds `wanted`.
/// Reads until `wanted` shows, and returns the offset of the next byte.
async fn until(from: &mut Frames, wanted: &str, seen: &mut Vec<u8>) -> u64 {
    loop {
        let frame = timeout(SOON, from.term()).await.unwrap().unwrap().unwrap();
        let (next, bytes) = match frame {
            Term::Output { offset, bytes } => (offset + bytes.len() as u64, bytes),
            // A screen is not output: it says where the output goes on.
            Term::Snapshot { offset, bytes } => (offset, bytes),
            _ => continue,
        };
        seen.extend(&bytes);
        if String::from_utf8_lossy(seen).contains(wanted) {
            return next;
        }
    }
}

fn terminal(session: &str, from: Option<u64>) -> Open {
    let size = TermSize { cols: 80, rows: 24 };
    Open::Terminal { session: session.to_owned(), from, size, screen: "screen".into() }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_types_once_and_comes_back_where_it_was() {
    let mut machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    let session = control.start_session(&mut machine).await;

    let (mut to, mut from, opened) =
        Phone::open(&control.connection, terminal(&session, None)).await;
    assert!(matches!(opened, Opened::Terminal { .. }), "{opened:?}");
    let input = |number, bytes: &str| Term::Input { number, bytes: bytes.into() };
    send_term(&mut to, &input(1, &mark("a"))).await.unwrap();
    let mut seen = Vec::new();
    let at = until(&mut from, "Mark-a2", &mut seen).await;
    send_term(&mut to, &Term::Seen { offset: at }).await.unwrap();

    // The connection goes and comes back, and the last input is sent again.
    send_term(&mut to, &input(2, &mark("b"))).await.unwrap();
    let mut seen = Vec::new();
    let at = until(&mut from, "Mark-b2", &mut seen).await;
    control.connection.close(0u32.into(), b"");
    let control = phone.control().await;
    let (mut to, mut from, _) =
        Phone::open(&control.connection, terminal(&session, Some(at))).await;
    send_term(&mut to, &input(2, &mark("b"))).await.unwrap();
    send_term(&mut to, &input(3, &mark("c"))).await.unwrap();
    let mut after = Vec::new();
    until(&mut from, "Mark-c2", &mut after).await;
    let after = String::from_utf8_lossy(&after);
    assert!(!after.contains("Mark-a2") && !after.contains("Mark-b2"), "{after}");

    // The end of the shell is told.
    send_term(&mut to, &input(4, &format!("exit{ENTER}"))).await.unwrap();
    loop {
        match timeout(SOON, from.term()).await.unwrap().unwrap() {
            Some(Term::Ended) => break,
            Some(_) => {}
            None => panic!("the stream ended without saying why"),
        }
    }
}

/// A computer that goes down ends the sessions a moment before the main process. That is no end that
/// a phone is told of: it keeps what it shows until they are back.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_goes_down_ends_no_session_on_the_phone() {
    let mut machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    let first = control.start_session(&mut machine).await;
    let start = Call::Start { app: None, folder: None, window: false };
    let Got::Started { session: second } = control.call(Some("second"), start.clone()).await else {
        panic!("no second session started")
    };
    let mut terminals = Vec::new();
    for session in [&first, &second] {
        let open = Phone::open(&control.connection, terminal(session, None)).await;
        assert!(matches!(open.2, Opened::Terminal { .. }), "{:?}", open.2);
        terminals.push(open);
    }
    // One holder goes without a word, and the shell of the other one is killed.
    kill(parent(shell(&machine, &first)));
    kill(shell(&machine, &second));
    tokio::time::sleep(Duration::from_millis(300)).await;
    machine.turn_off();
    while let Ok(Some(event)) = timeout(SOON, control.from.next::<Event>()).await.unwrap() {
        assert!(!matches!(event, Event::Ended { .. }), "{event:?}");
    }
    for (_to, mut from, _) in terminals {
        while let Ok(Some(frame)) = timeout(SOON, from.term()).await.unwrap() {
            assert!(!matches!(frame, Term::Ended), "the terminal was told of an end");
        }
    }

    // Where the computer goes on, a shell that was killed is over.
    machine.turn_on();
    let mut control = phone.control().await;
    let Got::Started { session } = control.call(Some("third"), start).await else {
        panic!("no third session started")
    };
    let (_to, mut from, _) = Phone::open(&control.connection, terminal(&session, None)).await;
    kill(shell(&machine, &session));
    let over = Event::Ended { session };
    while timeout(SOON, control.from.next::<Event>()).await.unwrap().unwrap().unwrap() != over {}
    let mut frame = async || timeout(SOON, from.term()).await.unwrap().unwrap();
    while !matches!(frame().await.expect("the terminal is told of the end"), Term::Ended) {}
}

#[cfg(unix)]
fn shell(machine: &Machine, session: &str) -> u32 {
    let socket = machine.home.join(".kalareach/run/s").join(session);
    kr_hold::Conn::connect(&socket, "test", false).unwrap().info().unwrap().shell
}

#[cfg(unix)]
fn parent(process: u32) -> u32 {
    let mut ps = std::process::Command::new("ps");
    let said = ps.args(["-o", "ppid=", "-p", &process.to_string()]).output().unwrap();
    String::from_utf8_lossy(&said.stdout).trim().parse().unwrap()
}

#[cfg(unix)]
fn kill(process: u32) {
    // SAFETY: a process that this test started.
    assert_eq!(unsafe { libc::kill(process as i32, libc::SIGKILL) }, 0);
}

/// What a phone types counts like what a window types, also for the next main process: plain sh
/// may go on running it unseen. The one nobody typed into goes with its window.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_shell_without_marks_that_a_phone_typed_into_outlives_its_window() {
    let mut machine = Machine::start();
    // Windows at the desk with plain sh in them, in which nobody types.
    let windows = ["desk01", "rest01"].map(|id| window_at_the_desk(&mut machine, id));
    let shown = |machine: &Machine| {
        let sessions = machine.status()["sessions"].as_array().unwrap().clone();
        sessions.iter().filter(|one| one["session"]["window"] == true).count()
    };
    let began = std::time::Instant::now();
    while shown(&machine) != 2 {
        assert!(began.elapsed() < SOON, "the windows aren't seen");
        std::thread::sleep(Duration::from_millis(50));
    }

    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let control = phone.control().await;
    let (mut to, mut from, opened) =
        Phone::open(&control.connection, terminal("desk01", None)).await;
    assert!(matches!(opened, Opened::Terminal { .. }), "{opened:?}");
    let typed = Term::Input { number: 1, bytes: "while :; do :; done\r".into() };
    send_term(&mut to, &typed).await.unwrap();
    // Not before the machine says that it is typed, and then the shell takes it up.
    let said =
        async { while !matches!(from.term().await.unwrap(), Some(Term::Typed { number: 1 })) {} };
    timeout(SOON, said).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    control.connection.close(0u32.into(), b"");
    drop((to, from));
    machine.restart();
    drop(windows);
    tokio::time::sleep(Duration::from_secs(45)).await;

    let sessions = machine.status()["sessions"].clone();
    let left = sessions.as_array().unwrap().iter().map(|one| &one["session"]["id"]);
    assert_eq!(left.collect::<Vec<_>>(), ["desk01"], "{sessions}");
}

/// Two windows show one session, the second with `kr open`: a phone has one row for it. Who has the
/// second window's own session open on a phone keeps that.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_two_windows_show_is_one_row_on_a_phone() {
    let mut machine = Machine::start();
    let _windows = ["first1", "second"].map(|id| window_at_the_desk(&mut machine, id));
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    let type_into = |machine: &Machine, session: &str, text: &str| {
        let socket = machine.home.join(".kalareach/run/s").join(session);
        let holder = kr_hold::Conn::connect(&socket, "typing", false).unwrap();
        holder.sender().unwrap().input(0, text.as_bytes()).unwrap();
    };
    let open = |machine: &Machine, id: &str| {
        let sessions = machine.status()["sessions"].as_array().unwrap().clone();
        let one = sessions.iter().find(|one| one["session"]["id"] == id).unwrap();
        let home = machine.home.join(".kalareach");
        let kr = env!("CARGO_BIN_EXE_kr");
        let line = format!("KR_HOME='{}' '{kr}' open {}\r", home.display(), one["number"]);
        type_into(machine, "second", &line);
    };
    let follow = || {
        let session = "second".to_owned();
        Call::Follow { session, epoch: String::new(), after: 0 }
    };
    let unfollow = || Call::Unfollow { session: "second".to_owned() };
    let gone = |event: &Event| matches!(event, Event::Ended { session } if session == "second");
    let shows = |event: &Event, another: bool| {
        assert!(!gone(event), "it left the list");
        matches!(event, Event::Session { session }
            if session.id == "second" && (session.app.as_deref() != Some("shell")) == another)
    };

    open(&machine, "first1");
    control.hear(gone).await;
    // As after a tap on something that it said earlier. From then on it stays.
    control.ask(None, None, follow()).await;
    control.hear(|event| shows(event, true)).await;
    control.ask(None, None, unfollow()).await;
    type_into(&machine, "first1", "exit\r");
    control.hear(|event| shows(event, false)).await;

    // The phone has it open when somebody types `kr open` in its window.
    control.ask(None, None, follow()).await;
    let _third = window_at_the_desk(&mut machine, "third1");
    control
        .hear(|event| matches!(event, Event::Session { session } if session.id == "third1"))
        .await;
    open(&machine, "third1");
    control.hear(|event| shows(event, true)).await;
    // Also over a restart, and once the phone has left it.
    drop(control);
    machine.restart();
    let ids = |machine: &Machine| {
        let sessions = machine.status()["sessions"].as_array().unwrap().clone();
        sessions.iter().filter(|one| one["session"]["id"] == "second").count()
    };
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(ids(&machine), 1);
    let mut control = phone.control().await;
    type_into(&machine, "third1", "exit\r");
    control.hear(|event| shows(event, false)).await;
}

/// A holder such as a window at the desk starts, and that window on it.
#[cfg(unix)]
fn window_at_the_desk(machine: &mut Machine, id: &str) -> kr_hold::Conn {
    let socket = machine.home.join(".kalareach/run/s").join(id);
    let env = vec![("PATH".into(), "/usr/bin:/bin".into())];
    let folder = machine.home.clone();
    let mut start = kr_hold::Start::new(id, socket.clone(), "/bin/sh".into(), folder, env);
    start.from_window = true;
    start.size = TermSize { cols: 80, rows: 24 };
    // What `/bin/sh` runs as: on a Mac it is bash.
    start.shells = ["sh", "bash", "dash"].map(String::from).to_vec();
    let mut holder = machine::kr(&machine.home)
        .arg("hold")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let said = serde_json::to_vec(&start).unwrap();
    std::io::Write::write_all(&mut holder.stdin.take().unwrap(), &said).unwrap();
    // Its socket is there once it says so, not once the process that was started has ended.
    let mut ready = String::new();
    std::io::Read::read_to_string(&mut holder.stdout.take().unwrap(), &mut ready).unwrap();
    holder.wait().unwrap();
    assert_eq!(ready.trim(), "ok");
    machine.sessions.push(id.into());
    let mut window = kr_hold::Conn::connect(&socket, "test", true).unwrap();
    window.attach(kr_hold::From::Now).unwrap();
    let announce = serde_json::json!({"to": "announce", "session": id});
    machine::write(&mut machine.socket(), &announce);
    window
}

/// Reads a frame of a terminal, says that it is drawn as a phone does, and returns its bytes and
/// whether they are a whole screen.
#[cfg(unix)]
async fn drawn(to: &mut SendStream, from: &mut Frames) -> (Vec<u8>, bool) {
    loop {
        let frame = timeout(SOON, from.term()).await.unwrap().unwrap().unwrap();
        let (offset, bytes, screen) = match frame {
            Term::Output { offset, bytes } => (offset + bytes.len() as u64, bytes, false),
            Term::Snapshot { offset, bytes } => (offset, bytes, true),
            _ => continue,
        };
        send_term(to, &Term::Seen { offset }).await.unwrap();
        return (bytes, screen);
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_goes_on_printing_takes_no_more_than_a_call_would() {
    let mut machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    let session = control.start_session(&mut machine).await;
    let (mut to, mut from, _) = Phone::open(&control.connection, terminal(&session, None)).await;
    let input = |number, text: String| Term::Input { number, bytes: text.into_bytes() };
    send_term(&mut to, &input(1, format!("yes is-this-still-printing{ENTER}"))).await.unwrap();

    let began = std::time::Instant::now();
    let mut took = 0;
    while began.elapsed() < std::time::Duration::from_secs(8) {
        took += drawn(&mut to, &mut from).await.0.len();
    }
    // A burst of a megabyte, then 100 kilobytes a second.
    assert!(took < 2 * 1024 * 1024, "{took} bytes in 8 seconds");

    // Stopped, the phone ends on what is on the screen, and the history comes after it.
    send_term(&mut to, &input(2, "\x03".into())).await.unwrap();
    send_term(&mut to, &input(3, format!("echo stopped-$((40+2)){ENTER}"))).await.unwrap();
    let mut last = Vec::new();
    while !String::from_utf8_lossy(&last).contains("stopped-42") {
        last = drawn(&mut to, &mut from).await.0;
    }
    loop {
        let (bytes, screen) = drawn(&mut to, &mut from).await;
        let text = String::from_utf8_lossy(&bytes);
        // More than 24 rows of it: what scrolled out of sight is there again.
        if screen && text.matches("is-this-still-printing").count() > 100 {
            assert!(text.contains("stopped-42"));
            break;
        }
    }

    // What comes a little at a time afterwards comes as it is, and brings no history again.
    send_term(&mut to, &input(4, format!("while sleep 0.2; do printf .; done{ENTER}")))
        .await
        .unwrap();
    let began = std::time::Instant::now();
    let mut took = 0;
    while began.elapsed() < std::time::Duration::from_secs(6) {
        took += drawn(&mut to, &mut from).await.0.len();
    }
    assert!(took < 100 * 1024, "{took} bytes for a few dots");
}

/// A screen comes at once and its history a moment later. A phone whose connection breaks in between
/// goes on from the screen it has, and is still brought the history.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_that_comes_back_before_the_history_still_gets_it() {
    let mut machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    let session = control.start_session(&mut machine).await;
    let (mut to, mut from, _) = Phone::open(&control.connection, terminal(&session, None)).await;
    let text = format!("echo first-$((1+1)); seq 60; echo last-$((1+1)){ENTER}");
    send_term(&mut to, &Term::Input { number: 1, bytes: text.into_bytes() }).await.unwrap();
    let mut all = Vec::new();
    while !String::from_utf8_lossy(&all).contains("last-2") {
        all.extend(drawn(&mut to, &mut from).await.0);
    }

    // A screen as at a new width, and the connection goes before its history comes. Asked for again
    // while the computer, which is busy, has not read everything into its own view yet.
    let (mut to, offset) = loop {
        let (to, mut from, _) = Phone::open(&control.connection, terminal(&session, None)).await;
        let (offset, screen) = loop {
            let frame = timeout(SOON, from.term()).await.unwrap().unwrap().unwrap();
            if let Term::Snapshot { offset, bytes } = frame {
                break (offset, String::from_utf8_lossy(&bytes).into_owned());
            }
        };
        if screen.contains("last-2") && !screen.contains("first-2") {
            break (to, offset);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    send_term(&mut to, &Term::Seen { offset }).await.unwrap();
    control.connection.close(0u32.into(), b"");

    let control = phone.control().await;
    let back = terminal(&session, Some(offset));
    let (mut to, mut from, _) = Phone::open(&control.connection, back).await;
    loop {
        let (bytes, screen) = drawn(&mut to, &mut from).await;
        if screen && String::from_utf8_lossy(&bytes).contains("first-2") {
            break;
        }
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn what_a_removed_phone_typed_and_no_program_took_is_never_typed() {
    // One short command, which the terminal holds already.
    let got = removed_while_nothing_reads(vec!["echo gone\r".into()], false).await;
    assert_eq!(got, 0);
    // Half a megabyte, most of it still on its way.
    let got = removed_while_nothing_reads(vec!["x".repeat(2048); 256], false).await;
    assert!(got <= 512, "{got} bytes of it were typed");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn also_when_the_phone_was_gone_before_it_was_removed() {
    let got = removed_while_nothing_reads(vec!["x".repeat(2048); 256], true).await;
    assert!(got <= 512, "{got} bytes of it were typed");
}

/// How many of the bytes that the phone typed at a program that wasn't reading it reads, after the
/// phone is removed.
#[cfg(unix)]
async fn removed_while_nothing_reads(typed: Vec<String>, gone_first: bool) -> u64 {
    let mut machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    let session = control.start_session(&mut machine).await;
    let (mut to, mut from, _) = Phone::open(&control.connection, terminal(&session, None)).await;
    let input = |number, bytes: String| Term::Input { number, bytes: bytes.into() };
    // A program that takes nothing for a while and then all that there is, byte by byte as it came.
    let got = machine.home.join("got");
    let run =
        format!("stty raw -echo; {}; sleep 3; cat >{}{ENTER}", mark("r").trim_end(), got.display());
    send_term(&mut to, &input(1, run)).await.unwrap();
    until(&mut from, "Mark-r2", &mut Vec::new()).await;
    for (number, bytes) in (2..).zip(typed) {
        send_term(&mut to, &input(number, bytes)).await.unwrap();
    }
    // On its way to the holder.
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    if gone_first {
        control.connection.close(0u32.into(), b"");
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    machine.remove(&phone.pairing);

    let size = || std::fs::metadata(&got).map(|file| file.len()).ok();
    let (mut last, mut now) = (None, size());
    let start = std::time::Instant::now();
    while now.is_none() || now != last {
        assert!(start.elapsed() < SOON, "it never read");
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        (last, now) = (now, size());
    }
    now.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn files_go_both_ways_and_localhost_is_forwarded() {
    let mut machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    let session = control.start_session(&mut machine).await;
    let connection = control.connection.clone();

    let upload = |name: &str| {
        let (connection, session, name) = (connection.clone(), session.clone(), name.to_owned());
        async move {
            let (mut to, from) = connection.open_bi().await.unwrap();
            let open = Open::Upload { session, name, size: 5, id: String::new() };
            send(&mut to, &open).await.unwrap();
            to.write_all(b"hello").await.unwrap();
            let opened: Opened =
                timeout(SOON, Frames::new(from).next()).await.unwrap().unwrap().unwrap();
            let Opened::Uploaded { file } = opened else { panic!("{opened:?}") };
            file
        }
    };
    let first = upload("../../notes.txt").await;
    let second = upload("notes.txt").await;
    let ours = if cfg!(unix) { "/tmp/kalareach-" } else { r"\Temp\kalareach\" };
    assert!(first.path.contains(ours), "{}", first.path);
    let uploads = std::path::Path::new(&session);
    assert!(
        std::path::Path::new(&first.path).ends_with(uploads.join("notes.txt")),
        "{}",
        first.path
    );
    let second_one = std::path::Path::new(&second.path);
    assert!(second_one.ends_with(uploads.join("notes-2.txt")), "{}", second.path);

    // A name that would hide the file is trimmed, also with a space in it.
    let third = upload(". .notes").await;
    assert!(std::path::Path::new(&third.path).ends_with(uploads.join("notes")), "{}", third.path);

    let open = Open::Download { path: second.path.clone() };
    let (_to, from, opened) = Phone::open(&connection, open).await;
    let Opened::Sending { file } = opened else { panic!("{opened:?}") };
    assert_eq!((file.size, file.mime.as_str()), (5, "text/plain"));
    let mut bytes = Vec::new();
    read_all(from.into_stream(), &mut bytes).await;
    assert_eq!(bytes, b"hello");

    let open = Open::Download { path: machine.home.join("none").to_string_lossy().into_owned() };
    let (.., opened) = Phone::open(&connection, open).await;
    assert!(matches!(opened, Opened::No { failure } if failure.why == Why::Gone));

    // A link in a reply may name a folder: the phone says which.
    let open = Open::Download { path: machine.home.to_string_lossy().into_owned() };
    let (.., opened) = Phone::open(&connection, open).await;
    let name = machine.home.file_name().unwrap_or_default().to_string_lossy();
    let folder = format!("This is a folder: {name}.");
    assert!(matches!(opened, Opened::No { failure } if failure.text == folder));

    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = server.accept().await {
            tokio::spawn(async move {
                let mut buf = [0; 4];
                while socket.read_exact(&mut buf).await.is_ok() {
                    socket.write_all(&buf).await.unwrap();
                }
            });
        }
    });
    let (mut to, from, opened) = Phone::open(&connection, Open::Forward { port }).await;
    assert!(matches!(opened, Opened::Forwarding), "{opened:?}");
    to.write_all(b"ping").await.unwrap();
    let mut from = from.into_stream();
    let mut answer = [0; 4];
    timeout(SOON, from.read_exact(&mut answer)).await.unwrap().unwrap();
    assert_eq!(&answer, b"ping");

    // Nothing listens on a port that was just freed.
    let free = port::free();
    let (.., opened) = Phone::open(&connection, Open::Forward { port: free }).await;
    assert!(matches!(opened, Opened::No { failure } if failure.why == Why::NothingThere));

    // A main process that stops during an upload leaves nothing under the file's name.
    let folder = std::path::Path::new(&first.path).parent().unwrap().to_owned();
    let files = || std::fs::read_dir(&folder).unwrap().count();
    let before = files();
    let (mut to, _from) = connection.open_bi().await.unwrap();
    let name = "half.txt".to_owned();
    let open = Open::Upload { session: session.clone(), name, size: 10, id: String::new() };
    send(&mut to, &open).await.unwrap();
    to.write_all(b"hello").await.unwrap();
    timeout(SOON, async {
        while files() == before {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the upload is being written");
    machine.restart();
    assert!(!folder.join("half.txt").exists(), "half a file stayed");
    // Uploads stay after the test otherwise. An uninstall in another run may have taken them.
    let _ = std::fs::remove_dir_all(&folder);
}

async fn read_all(mut from: RecvStream, into: &mut Vec<u8>) {
    let mut buf = [0; 4096];
    while let Some(n) = timeout(SOON, from.read(&mut buf)).await.unwrap().unwrap() {
        into.extend(&buf[..n]);
    }
}

/// What waits in a session behind something slow is not typed once the phone has given up on it.
// On Windows `sleep` is the shell's own, and no program comes in front.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn what_waits_in_a_session_too_long_is_not_typed() {
    let mut machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    let session = control.start_session(&mut machine).await;
    let front = async |key: &str, value: &str| {
        let start = std::time::Instant::now();
        loop {
            let now = machine.status()["sessions"][0]["session"].clone();
            if now[key] == value {
                return now["front"].as_u64().unwrap();
            }
            assert!(start.elapsed() < SOON, "{value} isn't in front: {now}");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    let say = |front, text: &str| Call::Say {
        session: session.clone(),
        front,
        text: text.to_owned(),
        files: Vec::new(),
        when: Default::default(),
    };
    let at_the_shell = front("app", "shell").await;
    assert_eq!(control.call(None, say(at_the_shell, "sleep 30")).await, Got::Done);
    let at_sleep = front("title", "sleep").await;

    // A program that reads nothing keeps the session busy for some seconds.
    control.ask(None, None, say(at_sleep, "one")).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let mut other = phone.control().await;
    let enter =
        Call::Press { session: session.clone(), front: at_sleep, keys: vec!["enter".into()] };
    other.ask(None, Some(1000), enter).await;
    let Got::No { failure } = other.reply().await else { panic!("it was typed") };
    assert_eq!(failure.text, "That got here too late, so nothing was done.");
    control.reply().await;
}
