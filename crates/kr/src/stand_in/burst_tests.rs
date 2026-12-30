// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A server says more at once than the plugin between it and the screen can read. This is a real plugin
//! in the real engine: only the screen, the server and the main process are the test.

use crate::plugins::module;
use kr_engine::{Asked, Down, Host, Instance, Level, Limits, May};
use kr_plugin_api::stand_in::{Act, Happened, Side, StandIn};
use kr_plugin_api::{Error, Event, On, Role, Start, Want};
use serde_json::{Value, json};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;
use tokio::runtime::Runtime;

const BURST: u64 = 5_000;

enum Heard {
    Act(Act, Vec<u8>, Asked),
    Down(Down),
}

struct Terminal(Sender<Heard>);

impl Host for Terminal {
    fn start(&self, _fresh: bool) -> (Start, Vec<u8>) {
        let about = StandIn {
            args: Vec::new(),
            folders: Default::default(),
            folder: String::new(),
            session: None,
            terminal: true,
            env: Default::default(),
            program: String::new(),
            real: String::new(),
            screen: String::new(),
            proxy: None,
            group: 1,
        };
        (
            Start {
                host: module::host("test", Default::default()),
                role: Role::StandIn(about),
                can: Vec::new(),
            },
            Vec::new(),
        )
    }

    fn want(&self, asked: Asked, want: Want, tail: Vec<u8>) {
        match want {
            Want::StandIn(act) => drop(self.0.send(Heard::Act(act, tail, asked))),
            _ => asked.failed(Error::NotAllowed, "not in this test"),
        }
    }

    fn cancelled(&self, _id: u64) {}

    fn lasts(&self, _on: &On) -> bool {
        false
    }

    fn log(&self, _level: Level, _line: String) {}

    fn down(&self, down: Down) {
        let _ = self.0.send(Heard::Down(down));
    }
}

struct Plugin {
    instance: Instance,
    heard: Receiver<Heard>,
    messages: u64,
}

impl Plugin {
    fn tell(&self, happened: Happened, tail: &[u8]) {
        self.instance.tell(&Event::StandIn(happened), tail);
    }

    fn says(&mut self, from: Side, message: &Value) -> u64 {
        self.messages += 1;
        let tail = message.to_string();
        let happened = Happened::Message {
            from,
            of: 1,
            message: self.messages,
            id: message.get("id").map(Value::to_string),
            method: message["method"].as_str().map(str::to_owned),
            size: tail.len() as u64,
            short: false,
        };
        self.tell(happened, tail.as_bytes());
        self.messages
    }

    /// The next act that this finds something in. Every act is done.
    fn until<T>(&self, mut find: impl FnMut(&Act, &[u8]) -> Option<T>) -> T {
        loop {
            match self.heard.recv_timeout(Duration::from_secs(60)).expect("nothing more came") {
                Heard::Act(act, tail, asked) => {
                    let found = find(&act, &tail);
                    asked.done();
                    if let Some(found) = found {
                        return found;
                    }
                }
                Heard::Down(down) => panic!("the plugin ended: {:?}", down.why),
            }
        }
    }

    fn sent(&self, side: Side) -> Value {
        self.until(|act, tail| match act {
            Act::Send { to, .. } if *to == side => Some(serde_json::from_slice(tail).unwrap()),
            _ => None,
        })
    }

    fn passed(&self) -> (u64, Side, Option<String>) {
        self.until(|act, _| match act {
            Act::Pass { message, to, id, .. } => Some((*message, *to, id.clone())),
            _ => None,
        })
    }
}

#[test]
fn a_burst_reaches_the_screen_and_the_main_process_in_order() {
    let runtime = Runtime::new().unwrap();
    let may = May {
        read: Vec::new().into(),
        own: std::env::temp_dir().join("nothing-is-written-here"),
        elsewhere: |_| false,
        run: None,
        http: None,
    };
    let (sender, heard) = mpsc::channel();
    let limits = Limits { again: &[], ..Limits::default() };
    let code = module::inside_in_full("codex").unwrap().code;
    let instance =
        Instance::new("codex", code, limits, may, runtime.handle().clone(), Terminal(sender));
    let mut plugin = Plugin { instance: instance.unwrap(), heard, messages: 0 };

    let knock = plugin.sent(Side::Server);
    plugin.says(Side::Server, &json!({ "id": knock["id"], "error": {} }));
    plugin.until(|act, _| matches!(act, Act::Draw { .. }).then_some(()));
    plugin.tell(Happened::Connected { conn: 1, pid: 1 }, &[]);
    plugin.says(Side::Screen, &json!({ "id": 0, "method": "initialize", "params": {} }));
    let (_, _, id) = plugin.passed();
    let id: Value = serde_json::from_str(&id.unwrap()).unwrap();
    plugin.says(Side::Server, &json!({ "id": id, "result": {} }));
    plugin.says(Side::Screen, &json!({ "method": "initialized" }));
    plugin.tell(Happened::Joined { conn: 2 }, &[]);
    assert_eq!(plugin.sent(Side::Main)["kind"], "hello");

    let first = plugin.messages + 1;
    let piece = json!({ "method": "item/agentMessage/delta", "params": { "delta": "a word " } });
    for _ in 0..BURST {
        plugin.says(Side::Server, &piece);
    }
    for message in first..first + BURST {
        for side in [Side::Screen, Side::Main] {
            assert_eq!(plugin.passed(), (message, side, None));
        }
    }
}
