//! A connection to a member's host, bound to the sign-in it was opened under.
//!
//! Every connection this device makes to a host whose grant answers to an organisation comes from
//! one place, the link, and the link returns it as a [`BoundTransport`]: the main connection, a
//! visit, a session link, a terminal view, the owner watcher's session and a push run's line all
//! live on one. It carries what the sign-in that was in force when the connection was opened, and
//! it ends the moment that sign-in is not the one in force: the account signed out, or another
//! signed in, or the same one signed in again.
//!
//! Which sign-in is in force is read from the status the account publishes, never from its store
//! after the connection is opened, so the question costs nothing and is asked of every call. A call
//! made after a sign-out has returned, whether it sends or waits for a frame, finds the connection
//! ended: it is not left to a task to have run first, and not to another caller that found the
//! change before it, since the status is read as it stands and not as it changed since the last
//! question. The words of why are kept before the connection is closed, so whoever finds it closed
//! can ask for them.
//!
//! A change the account object does not publish is not heard: another process of the application
//! that shares its store on a desktop, or a publish whose status could not be read. The keeper of
//! the lease finds it at its next request, and the host ends the lease within fifteen minutes.
//!
//! A connection that presents no lease of its own (a session link, a terminal view) serves the
//! person only while the keeper of this sign-in holds a lease the host took: until then its
//! requests end it, so a link opened after a switch to an account whose lease the host refuses is
//! not served on the lease of the account before. A connection that presents its own is judged by
//! the host on that lease. Owner decisions and setup also check the keeper at dispatch.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use kr_client::error::{ClientError, Result};
use kr_client::organisation::LeaseStop;
use kr_client::services::account::AccountStatus;
use kr_client::transport::DeviceEnd;
use kr_client::transport::{ControlTransport, Reach, SendOutcome, StreamOpener, TransportFuture};
use kr_protocol::envelope::ControlFrame;
use kr_protocol::error::ProtocolError;
use kr_protocol::frame::StreamHeader;
use kr_protocol::hello::{ActionWindow, ReceiveLimits};
use kr_protocol::ids::ConnectionId;
use kr_protocol::method::Method;
use tokio::sync::{Notify, watch};

/// Whether the keeper of the bound sign-in holds a lease the host took, and otherwise the stop that
/// says why not.
pub type LeaseGate = Arc<dyn Fn() -> std::result::Result<(), LeaseStop> + Send + Sync>;

/// What a bound connection is bound to, and what became of it.
pub struct Binding {
    /// The sign-in the connection was opened under.
    generation: String,
    /// What the account publishes. It is read as it stands and never marked as seen, so every look
    /// finds a change published since the connection was opened, whichever look found it first and
    /// whether or not the reason has been kept yet.
    published: watch::Receiver<AccountStatus>,
    lease: LeaseGate,
    /// Whether the connection has presented a lease of its own, which the host then judges.
    presented: AtomicBool,
    inner: Arc<dyn ControlTransport>,
    /// Why the connection ended, once it did: the first reason is the one kept.
    stop: OnceLock<DeviceEnd>,
}

impl Binding {
    fn new(
        inner: Arc<dyn ControlTransport>,
        generation: String,
        changes: watch::Receiver<AccountStatus>,
        lease: LeaseGate,
    ) -> Arc<Self> {
        Arc::new(Self {
            generation,
            published: changes,
            lease,
            presented: AtomicBool::new(false),
            inner,
            stop: OnceLock::new(),
        })
    }

    /// The reason the connection has ended, finding out first whether it should have: nothing is
    /// read of the account's store, only what it published.
    fn check(&self) -> Option<DeviceEnd> {
        if let Some(stop) = self.stop.get() {
            return Some(stop.clone());
        }
        self.account_left().map(|stop| self.end(&stop))
    }

    /// Why the account that published last is not the sign-in this connection was opened under, when
    /// it is not. Nothing is marked or kept here, so a caller that asks while another is between
    /// finding the change and keeping the reason finds the change too.
    fn account_left(&self) -> Option<LeaseStop> {
        if matches!(self.published.has_changed(), Ok(false)) {
            return None;
        }
        match &*self.published.borrow() {
            AccountStatus::SignedIn { generation, .. } if *generation == self.generation => None,
            AccountStatus::SignedIn { .. } => Some(LeaseStop::AccountChanged),
            AccountStatus::SignedOut | AccountStatus::Ended => Some(LeaseStop::SignIn),
        }
    }

    /// Keeps `stop` as the reason (unless one is kept), then ends the connection, so that whoever
    /// is woken by the end finds the reason.
    fn end(&self, stop: &LeaseStop) -> DeviceEnd {
        let error = self
            .stop
            .get_or_init(|| DeviceEnd {
                error: ProtocolError::new(stop.code(), stop.to_string()),
                action: stop.user_action(),
            })
            .clone();
        self.inner.close();
        error
    }

    /// Ends a connection that presents no lease of its own when it is asked for something that only
    /// a lease the host took allows and the keeper of this sign-in holds none. The presentation of
    /// a lease is what gets one, so it is always allowed, and a connection that has made one is
    /// judged by the host on it.
    fn gate(&self, frame: &ControlFrame) -> Option<DeviceEnd> {
        let method = match frame {
            ControlFrame::Request(request) => request.method.as_str(),
            ControlFrame::Mutation(request) => request.method.as_str(),
            _ => return None,
        };
        if method == Method::MembershipPresent.as_str() {
            self.presented.store(true, Ordering::Release);
            return None;
        }
        if [
            Method::OwnerConfirmationRequest,
            Method::OwnerConfirmationComplete,
            Method::PluginSetup,
        ]
        .iter()
        .any(|protected| method == protected.as_str())
        {
            return (self.lease)().err().map(|stop| self.end(&stop));
        }
        self.gate_use()
    }

    /// The gate for what only a lease the host took allows, with no frame to read it from: a data
    /// stream, which the host judges on the connection's lease like any request.
    fn gate_use(&self) -> Option<DeviceEnd> {
        if self.presented.load(Ordering::Acquire) {
            return None;
        }
        (self.lease)().err().map(|stop| self.end(&stop))
    }
}

/// A transport that ends when the sign-in it was opened under is not in force.
pub struct BoundTransport {
    binding: Arc<Binding>,
    /// Told when the transport is closed or dropped, so its task ends with it.
    over: Arc<Notify>,
}

impl std::fmt::Debug for BoundTransport {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BoundTransport")
            .field("inner", &self.binding.inner)
            .finish_non_exhaustive()
    }
}

impl BoundTransport {
    /// `inner`, bound to the sign-in `generation`, whose changes `gate_changes` and `task_changes`
    /// report (each subscribed before the sign-in was read). `lease` says whether the keeper holds a
    /// lease the host took.
    pub fn over(
        inner: Arc<dyn ControlTransport>,
        generation: String,
        gate_changes: watch::Receiver<AccountStatus>,
        mut task_changes: watch::Receiver<AccountStatus>,
        lease: LeaseGate,
    ) -> Arc<dyn ControlTransport> {
        let binding = Binding::new(inner, generation, gate_changes, lease);
        let over = Arc::new(Notify::new());
        let watching = Arc::clone(&binding);
        let ended = Arc::clone(&over);
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::select! {
                    () = ended.notified() => return,
                    changed = task_changes.changed() => {
                        if changed.is_err() {
                            return;
                        }
                    }
                }
                if watching.check().is_some() {
                    return;
                }
            }
        });
        Arc::new(Self { binding, over })
    }

    /// Why the connection ended, when it has, and the moment it should have if it has not.
    #[must_use]
    pub fn stopped(&self) -> Option<DeviceEnd> {
        self.binding.check()
    }
}

impl Drop for BoundTransport {
    fn drop(&mut self) {
        self.over.notify_one();
    }
}

impl ControlTransport for BoundTransport {
    fn supports_draft_clear(&self) -> bool {
        self.binding.inner.supports_draft_clear()
    }

    fn supports_draft_revision(&self) -> bool {
        self.binding.inner.supports_draft_revision()
    }

    fn supports_plugin_setup(&self) -> bool {
        self.binding.inner.supports_plugin_setup()
    }

    fn host_states_placement_reading(&self) -> bool {
        self.binding.inner.host_states_placement_reading()
    }

    fn connection_id(&self) -> ConnectionId {
        self.binding.inner.connection_id()
    }

    fn limits(&self) -> ReceiveLimits {
        self.binding.inner.limits()
    }

    fn initial_action_window(&self) -> ActionWindow {
        self.binding.inner.initial_action_window()
    }

    fn reach(&self) -> Option<Reach> {
        self.binding.inner.reach()
    }

    fn ended_by_this_device(&self) -> Option<DeviceEnd> {
        self.stopped()
    }

    fn send<'a>(&'a self, frame: &'a ControlFrame) -> TransportFuture<'a, ()> {
        Box::pin(async move {
            if self.binding.check().is_some() || self.binding.gate(frame).is_some() {
                return Err(ClientError::ConnectionEnded);
            }
            self.binding.inner.send(frame).await
        })
    }

    fn send_before<'a>(
        &'a self,
        frame: &'a ControlFrame,
        not_after: tokio::time::Instant,
        wanted: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> TransportFuture<'a, SendOutcome> {
        Box::pin(async move {
            if self.binding.check().is_some() || self.binding.gate(frame).is_some() {
                return Ok(SendOutcome::NoneWent);
            }
            let authorised =
                || self.binding.gate(frame).is_none() && self.binding.check().is_none() && wanted();
            self.binding
                .inner
                .send_before(frame, not_after, &authorised)
                .await
        })
    }

    fn claim_receiver(&self) -> Result<()> {
        self.binding.inner.claim_receiver()
    }

    fn recv(&self) -> TransportFuture<'_, Option<ControlFrame>> {
        Box::pin(async move {
            let frame = self.binding.inner.recv().await;
            // What was read from the host after the account left is not handed on.
            if self.binding.check().is_some() {
                return Err(ClientError::ConnectionEnded);
            }
            frame
        })
    }

    fn stream_opener(&self) -> Option<Arc<dyn StreamOpener>> {
        let inner = self.binding.inner.stream_opener()?;
        Some(Arc::new(BoundOpener {
            binding: Arc::clone(&self.binding),
            inner,
        }))
    }

    fn revoke_streams(&self) {
        self.binding.inner.revoke_streams();
    }

    fn close(&self) {
        self.over.notify_one();
        self.binding.inner.close();
    }

    fn is_closed(&self) -> bool {
        self.binding.inner.is_closed()
    }

    fn can_send(&self) -> bool {
        self.binding.check().is_none() && self.binding.inner.can_send()
    }
}

/// The data streams of a bound connection: one opens only while the sign-in the connection was
/// opened under is in force, and, for a connection that presents no lease of its own, while the
/// keeper of that sign-in holds a lease the host took.
struct BoundOpener {
    binding: Arc<Binding>,
    inner: Arc<dyn StreamOpener>,
}

impl std::fmt::Debug for BoundOpener {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BoundOpener")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

impl StreamOpener for BoundOpener {
    fn open(&self, header: StreamHeader) -> TransportFuture<'_, kr_transport::streams::DataStream> {
        Box::pin(async move {
            if self.binding.check().is_some() || self.binding.gate_use().is_some() {
                return Err(ClientError::ConnectionEnded);
            }
            self.inner.open(header).await
        })
    }

    fn revoked(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        self.inner.revoked()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A connection that only knows when it is closed, and whether its host stated the placement
    /// reading.
    #[derive(Debug, Default)]
    struct Closing(AtomicBool, bool);

    impl ControlTransport for Closing {
        fn host_states_placement_reading(&self) -> bool {
            self.1
        }

        fn connection_id(&self) -> ConnectionId {
            unreachable!("the connection is only asked whether it ended")
        }

        fn limits(&self) -> ReceiveLimits {
            unreachable!("the connection is only asked whether it ended")
        }

        fn initial_action_window(&self) -> ActionWindow {
            unreachable!("the connection is only asked whether it ended")
        }

        fn ended_by_this_device(&self) -> Option<kr_client::transport::DeviceEnd> {
            None
        }

        fn send<'a>(&'a self, _: &'a ControlFrame) -> TransportFuture<'a, ()> {
            unreachable!("the connection is only asked whether it ended")
        }

        fn send_before<'a>(
            &'a self,
            _: &'a ControlFrame,
            _: tokio::time::Instant,
            wanted: &'a (dyn Fn() -> bool + Send + Sync),
        ) -> TransportFuture<'a, SendOutcome> {
            Box::pin(async move {
                Ok(if wanted() {
                    SendOutcome::Whole
                } else {
                    SendOutcome::NoneWent
                })
            })
        }

        fn claim_receiver(&self) -> Result<()> {
            unreachable!("the connection is only asked whether it ended")
        }

        fn recv(&self) -> TransportFuture<'_, Option<ControlFrame>> {
            unreachable!("the connection is only asked whether it ended")
        }

        fn stream_opener(&self) -> Option<Arc<dyn StreamOpener>> {
            None
        }

        fn revoke_streams(&self) {}

        fn close(&self) {
            self.0.store(true, Ordering::SeqCst);
        }

        fn is_closed(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    fn signed_in(generation: &str) -> AccountStatus {
        AccountStatus::SignedIn {
            email: None,
            name: None,
            scopes: Vec::new(),
            generation: generation.to_owned(),
        }
    }

    /// Two callers ask whether the account left, one just after the other, and the first has found
    /// the change but not yet kept the reason. The second still finds the connection ended.
    #[test]
    fn a_second_look_finds_the_change_the_first_has_not_yet_recorded() {
        let (account, status) = watch::channel(signed_in("first"));
        let inner = Arc::new(Closing::default());
        let binding = Binding::new(
            Arc::clone(&inner) as Arc<dyn ControlTransport>,
            "first".to_owned(),
            status,
            Arc::new(|| Ok(())),
        );
        account.send_replace(AccountStatus::SignedOut);

        assert_eq!(binding.account_left(), Some(LeaseStop::SignIn));
        assert!(
            binding.check().is_some(),
            "the account left, and the connection is not ended"
        );
        assert!(inner.0.load(Ordering::SeqCst), "the connection was closed");
    }

    #[test]
    fn owner_decisions_require_a_current_lease_even_after_presentation() {
        use kr_protocol::envelope::{ParamsValue, Request};
        for method in [
            Method::OwnerConfirmationRequest,
            Method::OwnerConfirmationComplete,
            Method::PluginSetup,
        ] {
            let (_account, status) = watch::channel(signed_in("first"));
            let binding = Binding::new(
                Arc::new(Closing::default()),
                "first".to_owned(),
                status,
                Arc::new(|| Err(LeaseStop::NotAMember)),
            );
            binding.presented.store(true, Ordering::Release);
            let frame = ControlFrame::Request(Request {
                request_id: kr_protocol::ids::RequestId::new(1),
                method: method.into(),
                method_version: method.entry().version,
                params: ParamsValue::from_typed(
                    &kr_protocol::agent_programs::HostAgentProgramsListParams {},
                )
                .expect("empty"),
            });
            assert!(binding.gate(&frame).is_some());
            assert!(binding.inner.is_closed());
        }
    }

    #[tokio::test]
    async fn the_writer_checks_the_visit_after_the_lease_read() {
        use kr_protocol::envelope::{ParamsValue, Request};
        let (_account, status) = watch::channel(signed_in("first"));
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = reads.clone();
        let bound = BoundTransport {
            binding: Binding::new(
                Arc::new(Closing::default()),
                "first".to_owned(),
                status,
                Arc::new(move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
            ),
            over: Arc::new(Notify::new()),
        };
        let method = Method::PluginSetup;
        let frame = ControlFrame::Request(Request {
            request_id: kr_protocol::ids::RequestId::new(1),
            method: method.into(),
            method_version: method.entry().version,
            params: ParamsValue::empty(),
        });
        let until = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        // The visit ends during the second lease read, inside the writer.
        let current = || reads.load(Ordering::SeqCst) < 2;
        let sent = bound
            .send_before(&frame, until, &current)
            .await
            .expect("write");
        assert_eq!(sent, SendOutcome::NoneWent);
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        assert_eq!(
            bound
                .send_before(&frame, until, &|| true)
                .await
                .expect("write"),
            SendOutcome::Whole
        );
    }

    #[tokio::test]
    async fn an_account_change_before_the_writer_leaves_no_submission() {
        use kr_protocol::envelope::{ParamsValue, Request};
        let (account, status) = watch::channel(signed_in("first"));
        let bound = BoundTransport {
            binding: Binding::new(
                Arc::new(Closing::default()),
                "first".to_owned(),
                status,
                Arc::new(|| Ok(())),
            ),
            over: Arc::new(Notify::new()),
        };
        let method = Method::HostAgentProgramsList;
        let frame = ControlFrame::Request(Request {
            request_id: kr_protocol::ids::RequestId::new(1),
            method: method.into(),
            method_version: method.entry().version,
            params: ParamsValue::from_typed(
                &kr_protocol::agent_programs::HostAgentProgramsListParams {},
            )
            .expect("parameters"),
        });
        account.send_replace(signed_in("second"));
        let until = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        assert!(matches!(
            bound.send_before(&frame, until, &|| true).await,
            Ok(SendOutcome::NoneWent)
        ));
        assert!(bound.is_closed());
    }

    /// A bound connection says what the transport under it says of its host's hello: a wrapper that
    /// dropped the flag would show every statement under the publisher's caption.
    #[test]
    fn a_bound_connection_says_what_its_transport_says_of_the_hosts_reading() {
        for says in [true, false] {
            let (_account, status) = watch::channel(signed_in("first"));
            let inner = Arc::new(Closing(AtomicBool::new(false), says));
            let bound = BoundTransport {
                binding: Binding::new(
                    inner as Arc<dyn ControlTransport>,
                    "first".to_owned(),
                    status,
                    Arc::new(|| Ok(())),
                ),
                over: Arc::new(Notify::new()),
            };
            assert_eq!(bound.host_states_placement_reading(), says);
        }
    }

    /// Opens of a data stream, counted: the inner connection is reached only when the opener lets
    /// the open through.
    #[derive(Debug, Default)]
    struct Counting(std::sync::atomic::AtomicU32);

    impl StreamOpener for Counting {
        fn open(&self, _: StreamHeader) -> TransportFuture<'_, kr_transport::streams::DataStream> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(ClientError::ConnectionEnded) })
        }

        fn revoked(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
            Box::pin(std::future::pending())
        }
    }

    fn header() -> StreamHeader {
        use kr_protocol::scalars::{Nullable, Uuid};

        StreamHeader {
            kind: kr_protocol::frame::StreamKind::AttachmentChunks,
            connection_id: ConnectionId::new(Uuid::from_bytes([1; 16])),
            stream_id: Nullable::null(),
            resource: kr_protocol::frame::StreamResource {
                environment_id: kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([2; 16])),
                session_id: Nullable::null(),
                attachment_id: Nullable::null(),
                transfer_id: Nullable::some(kr_protocol::ids::TransferId::new(Uuid::from_bytes(
                    [3; 16],
                ))),
            },
        }
    }

    /// A data stream opens only under the sign-in its connection was opened under: once the account
    /// has left, the open is refused, the connection is closed and the inner opener is never
    /// reached. While the sign-in stands, the open goes through to it.
    #[tokio::test]
    async fn a_stream_does_not_open_after_the_account_left() {
        let (account, status) = watch::channel(signed_in("first"));
        let inner = Arc::new(Closing::default());
        let counting = Arc::new(Counting::default());
        let binding = Binding::new(
            Arc::clone(&inner) as Arc<dyn ControlTransport>,
            "first".to_owned(),
            status,
            Arc::new(|| Ok(())),
        );
        let opener = BoundOpener {
            binding,
            inner: Arc::clone(&counting) as Arc<dyn StreamOpener>,
        };

        let _ = opener.open(header()).await;
        assert_eq!(counting.0.load(Ordering::SeqCst), 1, "the sign-in stands");

        account.send_replace(AccountStatus::SignedOut);
        let refused = opener.open(header()).await.expect_err("the account left");
        assert!(matches!(refused, ClientError::ConnectionEnded));
        assert_eq!(counting.0.load(Ordering::SeqCst), 1, "nothing was opened");
        assert!(inner.0.load(Ordering::SeqCst), "the connection was closed");
    }

    /// A connection that presents no lease of its own opens a stream only while the keeper of its
    /// sign-in holds a lease the host took; one that presented its own is judged by the host.
    #[tokio::test]
    async fn a_stream_does_not_open_without_a_lease_the_host_took() {
        let (_account, status) = watch::channel(signed_in("first"));
        let inner = Arc::new(Closing::default());
        let counting = Arc::new(Counting::default());
        let binding = Binding::new(
            Arc::clone(&inner) as Arc<dyn ControlTransport>,
            "first".to_owned(),
            status,
            Arc::new(|| Err(LeaseStop::SignIn)),
        );
        let opener = BoundOpener {
            binding: Arc::clone(&binding),
            inner: Arc::clone(&counting) as Arc<dyn StreamOpener>,
        };

        let refused = opener.open(header()).await.expect_err("no lease is held");
        assert!(matches!(refused, ClientError::ConnectionEnded));
        assert_eq!(counting.0.load(Ordering::SeqCst), 0, "nothing was opened");

        assert!(inner.0.load(Ordering::SeqCst), "the connection was ended");

        // One that presented a lease of its own is judged by the host on it, whatever the keeper
        // of the sign-in holds.
        let (_account, status) = watch::channel(signed_in("first"));
        let binding = Binding::new(
            Arc::new(Closing::default()) as Arc<dyn ControlTransport>,
            "first".to_owned(),
            status,
            Arc::new(|| Err(LeaseStop::SignIn)),
        );
        binding.presented.store(true, Ordering::Release);
        let opener = BoundOpener {
            binding,
            inner: Arc::clone(&counting) as Arc<dyn StreamOpener>,
        };
        let _ = opener.open(header()).await;
        assert_eq!(
            counting.0.load(Ordering::SeqCst),
            1,
            "the host judges its lease"
        );
    }
}
