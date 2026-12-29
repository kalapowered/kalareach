// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a real `kr main` does when the first relay goes away.

#[allow(dead_code)]
mod machine;

use kr_net::iroh::SecretKey;
use kr_net::{About, Frames, send};
use kr_wire::{Event, Hello, Open};
use machine::{Machine, SOON, read};
use std::time::{Duration, Instant};
use tokio::time::timeout;

#[tokio::test(flavor = "multi_thread")]
async fn phones_find_the_computer_on_the_second_relay() {
    let machine = Machine::start();
    kr_net::testing::local();
    let key = SecretKey::generate();
    let paired = {
        let endpoint = kr_net::endpoint(key.clone(), &[]).await.unwrap();
        let (mut socket, code) = machine.show_code();
        let about = About { name: "Riley's iPhone".into(), system: "iOS 27.2".into() };
        let paired = timeout(SOON, kr_net::pair(&endpoint, &code, &about, |_| {}, |_| true))
            .await
            .unwrap()
            .unwrap();
        while read(&mut socket).expect("news that it paired")["news"]["news"] != "paired" {}
        endpoint.close().await;
        paired
    };

    kr_net::testing::stop_first_relay();

    // A phone that starts now knows the computer only by its key and our relays.
    let started = Instant::now();
    loop {
        let endpoint = kr_net::endpoint(key.clone(), &[]).await.unwrap();
        let address = kr_net::address(paired.machine);
        let connect = endpoint.connect(address, kr_wire::ALPN);
        if let Ok(Ok(connection)) = timeout(Duration::from_secs(2), connect).await {
            let (mut to, from) = connection.open_bi().await.unwrap();
            let hello = Hello {
                wire: kr_wire::WIRE,
                app: "test".into(),
                name: "Riley's iPhone".into(),
                system: "iOS 27.2".into(),
            };
            send(&mut to, &Open::Control { hello }).await.unwrap();
            let welcome = timeout(SOON, Frames::new(from).next::<Event>()).await.unwrap();
            assert!(matches!(welcome, Ok(Some(Event::Welcome { .. }))), "{welcome:?}");
            break;
        }
        assert!(started.elapsed() < SOON, "the computer never showed up on the second relay");
        endpoint.close().await;
    }
}
