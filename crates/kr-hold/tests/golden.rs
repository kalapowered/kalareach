// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the first holder sent, byte for byte. A holder can't be updated while it runs, so every
//! later `kr` has to read this. Don't change the file.

use kr_hold::proto::{self, Msg};
use kr_wire::TermSize;

const FIRST: &[u8] = include_bytes!("golden.bin");

fn messages(mut bytes: &[u8]) -> Vec<Msg> {
    let mut all = Vec::new();
    while let Some((kind, body)) = proto::read(&mut bytes).unwrap() {
        all.push(Msg::decode(kind, body));
    }
    all
}

#[test]
fn an_old_holder_is_still_understood() {
    let mut old = messages(FIRST).into_iter();
    let mut next = move || old.next().expect("another message");
    let size = |cols, rows| TermSize { cols, rows };

    let Msg::Welcome(welcome) = next() else { panic!() };
    assert_eq!((welcome.version.as_str(), welcome.session.as_str()), ("0.1.0", "golden"));
    assert_ne!(welcome.instance, 0);
    let Msg::Reply(attached, _) = next() else { panic!() };
    assert_eq!((attached.id, attached.first, attached.next, attached.fresh), (1, 0, 2, true));
    assert!(matches!(next(), Msg::Size(at) if at == size(80, 24)));
    assert!(matches!(next(), Msg::Desk(desk) if desk.window && desk.typed == 0));
    assert!(matches!(next(), Msg::Output { offset: 0, bytes } if bytes == b"$ "));
    assert!(matches!(next(), Msg::Size(at) if at == size(100, 30)));
    assert!(matches!(next(), Msg::Desk(desk) if desk.typed > 0));
    assert!(matches!(next(), Msg::Typed(1)));
    assert!(matches!(next(), Msg::Output { offset: 2, bytes } if bytes.starts_with(b"echo gold")));
    let Msg::Reply(stashed, blob) = next() else { panic!() };
    assert_eq!((stashed.id, stashed.error.as_deref(), blob.len()), (2, None, 0));
    let Msg::Reply(kept, blob) = next() else { panic!() };
    assert_eq!((kept.id, kept.found, blob.as_slice()), (3, true, &b"kept"[..]));
    let Msg::Reply(reply, _) = next() else { panic!() };
    let info = reply.info.expect("info");
    assert_eq!((info.holder, info.shell, info.front, info.size), (3, 4, 4, size(100, 30)));
    assert_eq!((info.first, info.next, info.tty.as_str()), (0, 21, "/dev/pts/0"));
    assert!(info.desk.window && info.from_window && !info.own_window && info.alone);
    let Msg::Reply(later, _) = next() else { panic!() };
    assert_eq!((later.id, later.error.as_deref()), (5, Some("unsupported")));
    assert!(matches!(next(), Msg::Desk(_)));
    assert!(matches!(next(), Msg::Typed(2)));
    assert!(matches!(next(), Msg::Output { offset: 21, bytes } if bytes == b"exit 3\r\n"));
    assert!(matches!(next(), Msg::Gap(4096)));
    let Msg::Ended(ended) = next() else { panic!() };
    assert_eq!((ended.exit, ended.signal, ended.typed), (Some(3), None, true));
}

#[test]
fn a_later_holder_may_say_more() {
    let later = [
        proto::frame(200, &[b"new"]),
        proto::frame(proto::SIZE, &[&[0, 90, 0, 20], b"and more"]),
        proto::frame(proto::ENDED, &[br#"{"exit":1,"why":"new"}"#]),
    ]
    .concat();
    let all = messages(&later);
    assert!(matches!(all[0], Msg::Unknown));
    assert!(matches!(all[1], Msg::Size(TermSize { cols: 90, rows: 20 })));
    assert!(matches!(&all[2], Msg::Ended(ended) if ended.exit == Some(1)));
}
