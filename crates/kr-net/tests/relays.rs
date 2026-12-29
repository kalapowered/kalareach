// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Choosing a relay, against one that runs here and one that only says that it does.

use kr_net::iroh::{RelayUrl, SecretKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// What is left of a relay that answers for its health and carries nothing.
async fn only_answers() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let url = format!("http://{}", listener.local_addr().expect("bound"));
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = [0; 2048];
                let got = socket.read(&mut request).await.unwrap_or(0);
                let healthz = request[..got].starts_with(b"GET /healthz ");
                let status = if healthz { "200 OK" } else { "404 Not Found" };
                let reply =
                    format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    url
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relay_that_answers_and_carries_nothing_is_left() {
    let (real, _server) = kr_net::testing::relay().await;
    let empty = only_answers().await;
    // SAFETY: the only test of this process, and nothing has read it yet.
    unsafe { std::env::set_var("KR_TEST_RELAY", format!("{empty},{real}")) };
    let (empty, real): (RelayUrl, RelayUrl) = (empty.parse().unwrap(), real.parse().unwrap());
    let endpoint = kr_net::relayed_endpoint(SecretKey::generate(), &[]).await.unwrap();

    assert_eq!(kr_net::instead_of(&endpoint, &empty).await, Some(real.clone()));
    assert!(!kr_net::works(&endpoint, &empty).await);
    assert!(kr_net::works(&endpoint, &real).await);
    assert_eq!(kr_net::instead_of(&endpoint, &real).await, None);
}
