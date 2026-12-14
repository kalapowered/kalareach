//! A cancelled reset watch must not retain a task after an orderly end.

mod support;

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Wake, Waker};
use std::time::Duration;

use kr_transport::ALPN;
use kr_transport::endpoint::connect;
use support::{allow_streams, direct_addr, paired_pair};

struct Witness {
    wakes: AtomicUsize,
}

impl Wake for Witness {
    fn wake(self: Arc<Self>) {
        self.wakes.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Path {
    Ordinary,
    CancelThenStop,
    CancelThenRead,
}

async fn exercise(path: Path) {
    tokio::time::timeout(Duration::from_secs(30), async {
        let (host, client) = paired_pair().await;
        let (server, device) = tokio::join!(
            async {
                host.endpoint.accept().await.expect("incoming").await.expect("connected")
            },
            connect(&client.endpoint, direct_addr(&host), ALPN)
        );
        let device = device.expect("connected");
        allow_streams(&server);
        let (mut sent, _client_read) = device.open_bi().await.expect("open stream");
        sent.write_all(b"ok").await.expect("two bytes");
        sent.finish().expect("FIN");
        let (_server_write, mut received) = server.accept_bi().await.expect("accept stream");
        // The transport acknowledged all data, but the application has not read any.
        assert_eq!(sent.stopped().await.expect("acknowledged FIN"), None);
        let witness = Arc::new(Witness {
            wakes: AtomicUsize::new(0),
        });
        if path != Path::Ordinary {
            let waker = Waker::from(Arc::clone(&witness));
            let mut context = Context::from_waker(&waker);
            let mut watch = std::pin::pin!(received.received_reset());
            assert!(watch.as_mut().poll(&mut context).is_pending());
        }
        let registered = Arc::strong_count(&witness);
        if path == Path::CancelThenStop {
            received.stop(0u32.into()).expect("explicit stop");
        } else {
            let mut bytes = [0; 2];
            received.read_exact(&mut bytes).await.expect("read the bytes");
            assert_eq!(&bytes, b"ok");
            assert_eq!(received.read(&mut bytes).await.expect("orderly end"), None);
        }
        let retained = Arc::strong_count(&witness);
        println!("stream {path:?} references after watch={registered} after terminal read or stop={retained}");
        drop(received);
        assert_eq!(registered, if path == Path::Ordinary { 1 } else { 2 });
        assert_eq!(retained, 1, "terminal path retained the reset watcher");
        assert_eq!(Arc::strong_count(&witness), 1);
        // A driver wake would also remove the watch and mask a missed cleanup.
        assert_eq!(witness.wakes.load(Ordering::Relaxed), 0);
        device.close(0u32.into(), b"done");
        server.close(0u32.into(), b"done");
    })
    .await
    .expect("bounded stream exchange");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_input_fin_has_no_retained_reader() {
    exercise(Path::Ordinary).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_stop_removes_the_cancelled_watch() {
    exercise(Path::CancelThenStop).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn orderly_fin_removes_the_cancelled_watch() {
    exercise(Path::CancelThenRead).await;
}
