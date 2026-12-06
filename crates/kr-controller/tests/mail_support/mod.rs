//! Mail submission through the sender a daemon attaches for email destinations.
//!
//! Kept apart from `net_support`, which other crates' suites include by path: only the suites that
//! declare this module depend on the delivery crate.

use std::sync::Arc;
use std::time::Duration;

use kr_controller::service::Controller;
use kr_delivery::destination::{DestinationKind, ExternalDestination, Idempotency};
use kr_delivery::external::{ExternalOutcome, ExternalSender as _};
use kr_protocol::delivery::{DestinationSecret, MailAccount, MailSecurity, SecretText};

/// Submits one message by the sender the daemon attached for email destinations, to a mail server
/// on loopback at `port`, the way a pass hands one over.
pub async fn submit_mail(controller: &Arc<Controller>, port: u16) -> ExternalOutcome {
    let senders = controller
        .delivery_runtime()
        .external_senders()
        .expect("the daemon attached its senders")
        .clone();
    let destination = ExternalDestination {
        kind: DestinationKind::Email,
        endpoint: "person@example.com".to_owned(),
        idempotency: Idempotency::Unsupported,
        credential: None,
    };
    let secret = DestinationSecret::Email {
        account: MailAccount {
            server: "127.0.0.1".to_owned(),
            port: kr_protocol::scalars::U64::new(u64::from(port)),
            security: MailSecurity::ImplicitTls,
            username: SecretText::new("alerts@example.com").expect("a user name"),
            password: SecretText::new("a-password").expect("a password"),
            from_address: "alerts@example.com".to_owned(),
        },
    };
    let message = kr_delivery::external::compose(
        DestinationKind::Email,
        kr_protocol::push::PushAlert::ApprovalWaiting,
        vec![kr_delivery::external::ContentLine {
            session_id: None,
            produced_at_ms: Some(kr_ipc::now_ms().get()),
            text: "A session is waiting.".to_owned(),
        }],
        &kr_worker::history_filter::HistoryFilter::new(
            kr_worker::history_filter::ViewerScope::owner(),
        ),
        &kr_protocol::grant::SessionSelector::Any,
        None,
    )
    .expect("a message");
    // The sender blocks on the daemon's runtime, as a pass does from its own thread.
    tokio::time::timeout(
        Duration::from_secs(20),
        tokio::task::spawn_blocking(move || senders.send(&destination, Some(&secret), &message)),
    )
    .await
    .expect("the submission ends")
    .expect("the submission's thread")
}
