// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Hands a sealed note to our server, which passes it to Apple or Google.

use crate::link::{Link, Pushable};
use kr_net::{Intro, IntroError};
use serde_json::json;
use std::future::Future;
use tokio::sync::OnceCell;

/// One sealed push.
pub struct Sealed<'a> {
    pub note: &'a str,
    pub id: &'a str,
    /// Shows a notification. A quiet one only wakes the app.
    pub loud: bool,
    /// Seconds that it is worth delivering.
    pub ttl: u64,
}

/// Who can be pushed to, and how: the link and our server, or a test.
pub trait Out: Send + Sync + 'static {
    /// The phones that have given a pass.
    fn phones(&self) -> Vec<Pushable>;

    /// Our server says that this phone's pass is no good any more.
    fn gone(&self, phone: &Pushable);

    fn push(
        &self,
        pass: &str,
        push: &Sealed<'_>,
    ) -> impl Future<Output = Result<(), IntroError>> + Send;
}

pub struct Server {
    link: Link,
    intro: OnceCell<Intro>,
}

impl Server {
    pub fn new(link: Link) -> Server {
        Server { link, intro: OnceCell::new() }
    }
}

impl Out for Server {
    fn phones(&self) -> Vec<Pushable> {
        self.link.pushable()
    }

    fn gone(&self, phone: &Pushable) {
        self.link.pass_gone(&phone.phone, &phone.pass);
    }

    async fn push(&self, pass: &str, push: &Sealed<'_>) -> Result<(), IntroError> {
        let connect = || async {
            let endpoint = self.link.endpoint().await.ok_or(IntroError::Unreachable)?;
            Ok::<_, IntroError>(Intro::new(&endpoint))
        };
        let intro = self.intro.get_or_try_init(connect).await?;
        let key = self.link.key();
        let body = json!({
            "key": key.public().to_string(),
            "pass": pass,
            "note": push.note,
            "id": push.id,
            "loud": push.loud,
            "ttl": push.ttl,
        });
        intro.post(key, "/push", &body.to_string()).await
    }
}
