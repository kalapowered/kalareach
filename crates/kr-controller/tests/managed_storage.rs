//! The daemon's carrier of its backup outbox, against the managed storage service.
//!
//! A real daemon, started from a configuration document that selects a storage service, and the
//! service on a loopback socket, answering as its contract states (`kr-service-stand-in`). The
//! generation each test admits is sealed with the writer key the daemon holds, which the test reads
//! from the daemon's own file-backed secret store, because the producer that will seal one belongs
//! to the host-backup task; and the owner's enrolment of that writer at the service is made by a
//! client with a key of its own, as the owner's device makes it.
//!
//! The daemon waits between two passes on a timer the test holds, so what these tests decide on is
//! how long the daemon asked to wait and not how long a wait took.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kr_client::services::account::{AccountToken, IssuedGrant, RefreshToken};
use kr_client::services::storage::STORAGE_PART_SIZE_BYTES;
use kr_client::services::{
    BackupManifestService, HttpService, ManagedBackupManifestService, ServiceFuture, ServiceHttp,
    ServiceSigner, managed_response_limits,
};
use kr_controller::account::{HostAccount, Service};
use kr_controller::backup::runtime::{OPERATOR_CEILING, TOKEN_CHECK};
use kr_controller::backup::store::{AttemptStatus, MadeFrom, Production, Remote};
use kr_controller::config::Outbound;
use kr_controller::quiet::{LONGEST_DELAY, Timer};
use kr_controller::service::{Clocks, Controller, ControllerSetup, WallClock};
use kr_controller::supervision::{LaunchOutcome, WorkerLaunch, WorkerSupervisor};
use kr_controller::testing::HeldTimer;
use kr_crypto::backup::{
    ArchivePlan, ArchiveRecipients, CollectionKind, KeyRotation, ObjectSource, SealedArchive,
    StagedObject, seal_archive, stage_object,
};
use kr_crypto::keys::{AuthorisationKeyPair, StoredEnvelopeKeyPair};
use kr_crypto::sign::{SigningTranscript, sign};
use kr_crypto::store::{StoreSelection, load_or_create_backup_writer, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::archive::{
    ArchiveCheckpoint, BACKUP_WRITER_DOMAIN, BackupWriterRecord, BackupWriterRecordPayload,
    TrustedWriter,
};
use kr_protocol::backup_read::{BackupBundle, BackupReadParams, BackupReadResult, BackupSignIn};
use kr_protocol::backup_setup::{
    BackupEnableCause, BackupEnableParams, BackupEnableResult, BackupLastAttempt, BackupSetupState,
    BackupStatusParams, BackupStatusResult, BackupStorageState, BackupStorageUnread,
    BackupUnusable,
};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::host_account::{
    AccountReport, AccountSignInParams, AccountState, AccountStatusParams, SignInUnavailable,
};
use kr_protocol::hostinfo::{DoctorStatus, HostDoctorResult};
use kr_protocol::ids::{
    ActionId, ArchiveId, BackupGeneration, BackupObjectId, BackupWriterRevision, BuildId, DeviceId,
};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::privacy::{
    PrivacyCompletion, PrivacyExported, PrivacyReport, PrivacyRetainedDeleteParams,
    PrivacyRetainedDeleteResult, PrivacySetParams, PrivacyStatusParams,
};
use kr_protocol::scalars::{AuthorisationKey, Nullable, Signature64, TimestampMs, Uuid};
use kr_protocol::service::{GatewayOrigin, ServiceRequestSigner};
use kr_service_stand_in::{ACCOUNT, Moment, Served, TOKEN, serve, short_budget};
use kr_transport::clock::ManualClock;

const CREATE: &str = "/api/storage/upload/create";
const PART: &str = "/api/storage/upload/part";
const ABORT: &str = "/api/storage/upload/abort";
const VOICE_METADATA_PATH: &str = "/api/voice/metadata";
const STATUS: &str = "/api/storage/status";
const MANIFEST: &str = "/api/backup/manifest";
const OBJECT_READ: &str = "/api/storage/object/read";
const SYNC: &str = "/api/sync/exchange";
const RETENTION: &str = "/api/storage/retention";
const COMPLETE: &str = "/api/storage/upload/complete";
const DELETE: &str = "/api/storage/object/delete";

/// A failure guard for a test that waits on a condition: the tests decide on what the daemon did,
/// and this only keeps one that went wrong from hanging.
async fn within<T>(what: &str, work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(180), work)
        .await
        .unwrap_or_else(|_| panic!("gave up waiting for {what}"))
}

#[derive(Debug)]
struct NoWorkers;

impl WorkerSupervisor for NoWorkers {
    fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
        LaunchOutcome::NotStarted {
            detail: "this test starts no workers".to_owned(),
        }
    }

    fn describe(&self) -> &'static str {
        "a supervisor that starts nothing"
    }
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

fn archive_id() -> ArchiveId {
    ArchiveId::new(Uuid::from_bytes([0x11; 16]))
}

fn object_id(seed: u8) -> BackupObjectId {
    BackupObjectId::new(Uuid::from_bytes([seed; 16]))
}

/// What the sign-in the host holds is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    /// No account is signed in.
    None,
    /// An account signed in at the service with the scope backup storage needs.
    Usable,
    /// An account signed in at the service without the scope, as one made before storage was
    /// selected is.
    WithoutTheScope,
    /// An account signed in at the service whose access token has run out and which the service
    /// does not answer a renewal for.
    NotRenewable,
}

/// What the test arranges before the daemon starts.
#[derive(Clone, Copy, Debug)]
struct Arrangement {
    token: Token,
    /// Whether the owner's device has enrolled the daemon's writer at the service.
    enrolled: bool,
    /// Whether backup storage is on for the account.
    backup_on: bool,
    /// Whether the configuration document selects the service.
    selects_the_service: bool,
    /// How the service meets the daemon's first question about backup storage, when it does not
    /// simply answer it.
    first_status: Option<Moment>,
    /// Whether the service is one its owner runs, which is not the managed account service: the
    /// daemon is given no standing for it as the account service, as a shipped daemon is not.
    owner_run: bool,
    /// Whether the host sits behind a proxy that holds a login, which stops every request to the
    /// service: the service's address is plain `http`, and no request goes to one through a proxy
    /// that holds a login.
    behind_a_stopped_login: bool,
}

impl Arrangement {
    const NORMAL: Self = Self {
        token: Token::Usable,
        enrolled: true,
        backup_on: true,
        selects_the_service: true,
        first_status: None,
        owner_run: false,
        behind_a_stopped_login: false,
    };

    /// The service is one the owner runs.
    const OWNER_RUN: Self = Self {
        owner_run: true,
        ..Self::NORMAL
    };
}

/// The owner's device: a key of its own, signing as an installation.
#[derive(Debug)]
struct Owner {
    key: AuthorisationKeyPair,
}

impl ServiceSigner for Owner {
    fn signer(&self) -> ServiceRequestSigner {
        ServiceRequestSigner::Installation
    }

    fn public_key(&self) -> AuthorisationKey {
        *self.key.public()
    }

    fn sign(&self, message: &[u8]) -> kr_client::Result<Signature64> {
        let transcript = SigningTranscript::from_canonical_bytes(
            ServiceRequestSigner::Installation.domain(),
            message.to_vec(),
        )
        .expect("a transcript");
        Ok(sign(&self.key, &transcript).expect("a signature"))
    }
}

/// The requests whose answers the service loses while the daemon is asked to delete a copy
/// ([`Rig::delete_retained_while_answers_are_lost`]): more than the passes the carrier can make
/// before the call is answered, which are the pass already under way, the passes its stored
/// wake-ups start, and the first one that begins after the call.
const ANSWERS_LOST: u32 = 16;

/// A daemon on a host tree, the service it selects, and the keys a test seals with.
struct Rig {
    served: Served,
    timer: Arc<HeldTimer>,
    controller: Arc<Controller>,
    client_endpoint: kr_ipc::paths::Endpoint,
    serving: Vec<tokio::task::JoinHandle<kr_controller::Result<()>>>,
    writer: AuthorisationKeyPair,
    owner: Arc<Owner>,
    sender: StoredEnvelopeKeyPair,
    device: StoredEnvelopeKeyPair,
    // Declared last: the directory is removed after every field above has let go of its files.
    host: kr_ipc::testing::TempHost,
}

impl Rig {
    async fn start(arrangement: Arrangement, timer: Arc<HeldTimer>) -> Self {
        Self::start_with(arrangement, timer, |_| {}).await
    }

    /// Starts as [`Self::start`] does, after `prepare` has put what a test needs into the host
    /// tree: the registry and the spools are the daemon's to open, so a closed session is made
    /// before it does.
    async fn start_with(
        arrangement: Arrangement,
        timer: Arc<HeldTimer>,
        prepare: impl FnOnce(&kr_ipc::testing::TempHost),
    ) -> Self {
        Self::start_on(arrangement, timer, Clocks::system(), prepare).await
    }

    /// Starts as [`Self::start_with`] does, on the clocks given.
    async fn start_on(
        arrangement: Arrangement,
        timer: Arc<HeldTimer>,
        clocks: Clocks,
        prepare: impl FnOnce(&kr_ipc::testing::TempHost),
    ) -> Self {
        let host = kr_ipc::testing::TempHost::create();
        prepare(&host);
        let served = serve().await;
        served.web().set_backup(arrangement.backup_on);
        if let Some(moment) = arrangement.first_status {
            served.web().fail(STATUS, 1, moment);
        }
        // The account system is down for the renewal: the grant stands and the token cannot be
        // renewed, which is not an answer that the sign-in ended.
        if matches!(arrangement.token, Token::NotRenewable) {
            served.web().fail_token_endpoint(503);
        }
        if arrangement.selects_the_service {
            if arrangement.behind_a_stopped_login {
                write_document_behind_a_login(&host, served.origin());
            } else {
                write_document(&host, Some(served.origin()));
            }
        }
        sign_in(&host, arrangement.token, served.origin()).await;
        let (controller, client_endpoint, serving) =
            start_daemon_on(&host, Arc::clone(&timer), clocks, arrangement.owner_run).await;
        let writer = daemon_writer(&host);
        let rig = Self {
            host,
            served,
            timer,
            controller,
            client_endpoint,
            serving,
            writer,
            owner: Arc::new(Owner {
                key: AuthorisationKeyPair::generate().expect("an owner key"),
            }),
            sender: StoredEnvelopeKeyPair::generate().expect("a producer key"),
            device: StoredEnvelopeKeyPair::generate().expect("a device key"),
        };
        if arrangement.enrolled {
            rig.owner_enrols_the_writer().await;
        }
        rig
    }

    /// The owner's device enrols the daemon's writer at the service, as it will for a host the
    /// owner trusts to back up.
    async fn owner_enrols_the_writer(&self) {
        let origin = GatewayOrigin::new(self.served.origin()).expect("the service's origin");
        let http: Arc<dyn ServiceHttp> = Arc::new(
            HttpService::with(
                origin.clone(),
                kr_client::services::HttpDeadlines::default(),
                managed_response_limits(),
            )
            .expect("a transport"),
        );
        let manifest =
            ManagedBackupManifestService::new(origin, http, Arc::clone(&self.owner) as _);
        let writer = self
            .controller
            .backup_runtime()
            .expect("a carrier")
            .writer_public_key();
        let record = enrolment(&self.owner.key, writer, archive_id(), 1);
        manifest
            .enrol(&record)
            .await
            .expect("the service enrols the writer");
    }

    /// Seals one generation as the daemon's writer would, and admits it to the daemon's outbox.
    /// The first generation also enrols the daemon's writer for the archive, which wakes the
    /// carrier once and the admission a second time. Returns the sealed archive and the ciphertext
    /// that was admitted, which the carrier gives back from its disk once the generation is done.
    fn admit(
        &self,
        generation: u64,
        objects: &[(u8, Vec<u8>)],
    ) -> (SealedArchive, Vec<StagedObject>) {
        admit(
            &self.controller,
            &self.writer,
            (&self.sender, &self.device),
            archive_id(),
            generation,
            objects,
        )
    }

    /// Enrols the daemon's writer for the archive, and returns once the carrier has looked at it
    /// and is idle again. What is admitted after that wakes the carrier once, and a carrier that
    /// is looking at the work the admission brought is not woken a second time by anything.
    async fn enrol_the_writer_and_let_the_carrier_settle(&self) {
        let runtime = self.controller.backup_runtime().expect("a carrier");
        // Nothing has woken the carrier since it began, so once the pass it began with has ended
        // it is idle, and the pass the enrolment wakes is the next one.
        let mut passes = runtime.passes();
        within("the pass the carrier began with", async {
            while *passes.borrow_and_update() < 1 {
                passes.changed().await.expect("the carrier is running");
            }
        })
        .await;
        self.controller
            .backup()
            .enrol_writer(self.writer.key_id(), archive_id(), kr_ipc::now_ms())
            .expect("the daemon enrols its own writer for the archive");
        within("the pass the enrolment woke", async {
            while *passes.borrow_and_update() < 2 {
                passes.changed().await.expect("the carrier is running");
            }
        })
        .await;
    }

    /// Admits a generation to an archive the daemon's writer is already enrolled for.
    fn admit_to_an_enrolled_archive(&self, generation: u64, objects: &[(u8, Vec<u8>)]) {
        seal_and_admit(
            &self.controller,
            &self.writer,
            (&self.sender, &self.device),
            archive_id(),
            generation,
            objects,
            false,
        );
    }

    /// Signs the host in again at the service with a usable grant. The grant is another grant
    /// than the one the host held, as a sign-in made by a person is.
    async fn sign_in_again(&self) {
        self.controller
            .host_account()
            .keep_for_test(IssuedGrant {
                client: kr_client::services::account::Client::Desktop,
                access_token: AccountToken::new(TOKEN).expect("a token"),
                expires_in_seconds: 3600,
                refresh_token: RefreshToken::new("a-refresh-token").expect("a token"),
                scopes: vec![
                    "openid".to_owned(),
                    "voice".to_owned(),
                    "backup.write".to_owned(),
                ],
                subject: "account-1".to_owned(),
            })
            .await;
    }

    /// Signs the host in at the service as another account than the one it held.
    async fn sign_in_as(&self, subject: &str) {
        self.sign_in_with(subject, TOKEN).await;
    }

    /// Signs the host in at the service as `subject`, with an access token the service issued.
    async fn sign_in_with(&self, subject: &str, token: &str) {
        self.controller
            .host_account()
            .keep_for_test(IssuedGrant {
                client: kr_client::services::account::Client::Desktop,
                access_token: AccountToken::new(token).expect("a token"),
                expires_in_seconds: 3600,
                refresh_token: RefreshToken::new("another-refresh-token").expect("a token"),
                scopes: vec![
                    "openid".to_owned(),
                    "voice".to_owned(),
                    "backup.write".to_owned(),
                ],
                subject: subject.to_owned(),
            })
            .await;
    }

    /// The service's origin as the daemon holds it.
    fn origin(&self) -> String {
        GatewayOrigin::new(self.served.origin())
            .expect("the service's origin")
            .as_str()
            .to_owned()
    }

    /// Records the owner's setup for the account signed in now, with the daemon's writer.
    fn set_up(&self) -> kr_controller::backup::store::SetupRecord {
        let mark = self
            .controller
            .host_account()
            .mark_at(&self.origin())
            .expect("an account is signed in");
        self.set_up_for(mark)
    }

    /// Records the owner's setup for the account `mark` names, whichever is signed in now.
    fn set_up_for(
        &self,
        mark: kr_client::services::AccountMark,
    ) -> kr_controller::backup::store::SetupRecord {
        let record = kr_controller::backup::store::SetupRecord {
            archive_id: archive_id(),
            origin: self.origin(),
            account_mark: mark.to_bytes(),
            recovery_public_key: *self.device.public(),
            kit_fingerprint: kr_client::recovery::kit_fingerprint(self.device.public()),
            writer_key_id: self.writer.key_id(),
            producer_key_id: daemon_producer(&self.host).key_id(),
            enabled_at_ms: TimestampMs::new(1_000),
        };
        self.controller
            .backup()
            .commit_setup(&record, false, TimestampMs::new(1_000), &|write| write())
            .expect("the setup is written");
        record
    }

    /// Whether the daemon's store holds `generation` as published.
    fn published(&self, generation: u64) -> bool {
        self.controller
            .backup()
            .generation(archive_id(), BackupGeneration::new(generation))
            .expect("the store reads")
            .is_some_and(|record| {
                record.production == Production::Complete && record.remote == Remote::Published
            })
    }

    /// How many generations of `archive` the daemon's store holds as published.
    fn published_of(&self, archive: ArchiveId) -> usize {
        self.controller
            .backup()
            .generations()
            .expect("the store reads")
            .iter()
            .filter(|record| {
                record.archive_id == archive
                    && record.production == Production::Complete
                    && record.remote == Remote::Published
            })
            .count()
    }

    /// Waits until `done` holds, looking again each time the daemon finishes a pass.
    async fn until(&self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let runtime = self.controller.backup_runtime().expect("a carrier");
        let mut passes = runtime.passes();
        within(what, async {
            while !done(self) {
                passes.changed().await.expect("the carrier is running");
            }
        })
        .await;
    }

    /// The daemon's diagnostics, as `kr doctor` asks for them.
    async fn doctor(&self) -> HostDoctorResult {
        let mut client = LocalClient::connect(&self.client_endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects");
        client
            .request(Method::HostDoctor, &())
            .await
            .expect("the call reaches the daemon")
            .expect("host.doctor is served on the local socket")
            .to_typed()
            .expect("a result of the declared shape")
    }

    /// What the doctor says of the producer.
    async fn production_check(&self) -> (DoctorStatus, String) {
        let result = self.doctor().await;
        let check = result
            .checks
            .iter()
            .find(|check| check.id() == "backup-production")
            .expect("the producer's check is reported");
        (check.status, check.detail().to_owned())
    }

    /// What the doctor tells a person to do about the storage service.
    async fn storage_remedy(&self) -> String {
        let result = self.doctor().await;
        result
            .checks
            .iter()
            .find(|check| check.id() == "managed-storage")
            .and_then(|check| check.remedy().map(str::to_owned))
            .expect("a remedy")
    }

    async fn storage_check(&self) -> (DoctorStatus, String) {
        let result = self.doctor().await;
        let check = result
            .checks
            .iter()
            .find(|check| check.id() == "managed-storage")
            .expect("the storage check is reported");
        (check.status, check.detail().to_owned())
    }

    /// Whether every backup attempt the daemon holds has ended.
    fn every_attempt_ended(&self) -> bool {
        self.controller
            .backup()
            .attempts()
            .expect("the store reads")
            .iter()
            .all(|attempt| attempt.status == AttemptStatus::Terminal)
    }

    /// Turns privacy mode on or off, through the daemon's local socket as a person does.
    async fn set_privacy(&self, enabled: bool) -> bool {
        set_privacy_at(&self.client_endpoint, self.host.environment_id(), enabled).await
    }

    /// Turns privacy mode on or off, as [`Self::set_privacy`] does, and returns the report the
    /// daemon answered with.
    async fn set_privacy_answered(&self, enabled: bool) -> PrivacyReport {
        let mut client = LocalClient::connect(&self.client_endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects");
        client
            .mutate(
                Method::PrivacySet,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(self.host.environment_id()),
                &PrivacySetParams { enabled },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("privacy mode changes")
            .to_typed()
            .expect("decodes")
    }

    /// Asks the daemon to delete the copy `privacy.status` lists under `reference`, as a person at
    /// this machine does.
    async fn delete_retained(
        &self,
        reference: &str,
    ) -> Result<PrivacyRetainedDeleteResult, ProtocolError> {
        delete_retained_at(&self.client_endpoint, self.host.environment_id(), reference).await
    }

    /// Asks the daemon to delete the copy `privacy.status` lists under `reference`, as
    /// [`Self::delete_retained`] does, while the service loses the answer to each of the first
    /// [`ANSWERS_LOST`] requests it is sent.
    ///
    /// The carrier sends a request for each pass it makes, and a call waits for the first pass
    /// that begins after it is made, which is the second when one was already under way. So the
    /// deletion is asked and not confirmed when the call answers whichever passes there were, and
    /// not only when the call's own pass is the first to send.
    ///
    /// The faults the carrier has not met stay in place when the call returns, because a pass
    /// that was already owed may still send after it: the case lifts them with
    /// `served.web().mend()`, which clears every fault of the service that has not been met, at
    /// the step that needs the service to answer.
    ///
    /// # Panics
    ///
    /// Panics when more requests reached the service than answers were lost, since the service
    /// then answered one and the call's answer says nothing of a lost one.
    async fn delete_retained_while_answers_are_lost(
        &self,
        reference: &str,
    ) -> Result<PrivacyRetainedDeleteResult, ProtocolError> {
        let web = self.served.web();
        let before = web.requests_to(DELETE);
        for nth in 1..=ANSWERS_LOST {
            web.fail(DELETE, nth, Moment::After);
        }
        let answered = self.delete_retained(reference).await;
        let sent = web.requests_to(DELETE) - before;
        assert!(
            sent <= usize::try_from(ANSWERS_LOST).expect("a small count"),
            "{sent} requests reached the service, more than the {ANSWERS_LOST} whose answers are lost"
        );
        answered
    }

    /// Where privacy mode stands, as `privacy.status` says.
    async fn privacy_report(&self) -> PrivacyReport {
        privacy_report_at(&self.client_endpoint).await
    }

    /// Whether privacy mode's last change has finished taking effect.
    async fn privacy_complete(&self) -> bool {
        matches!(
            self.privacy_report().await.completion,
            PrivacyCompletion::Complete
        )
    }

    /// Waits until the producer has looked at its checks `looks` times in all.
    async fn production_looked(&self, looks: u64) {
        let mut seen = self.controller.production_looks();
        within("the producer's look", async {
            while *seen.borrow_and_update() < looks {
                seen.changed().await.expect("the producer is running");
            }
        })
        .await;
    }

    /// Waits until the producer has ended a look that began after now, and so after what the test
    /// changed before it called this. A look writes what it found and counts itself afterwards, so
    /// the count says that a look ended and not when it began: a look under way now ends first, with
    /// what it found before the change. The look that ends after that one began after it ended; the
    /// producer is signalled for each of the two.
    #[cfg(unix)]
    async fn production_looked_afresh(&self) {
        let looked = *self.controller.production_looks().borrow();
        for ended in 1..=2 {
            self.controller.backup().signals().produce.notify_one();
            self.production_looked(looked + ended).await;
        }
    }

    /// Waits until the doctor's check of the producer says `words`, and returns what it said. Called
    /// after [`Self::production_looked_afresh`], it finds the words of a look that began after the
    /// change, or of one after that. Called after a generation is published, it finds what the
    /// producer writes when its pass returns, which can come after the publication.
    async fn production_says(&self, words: &str) -> (DoctorStatus, String) {
        let mut said = None;
        let found = tokio::time::timeout(Duration::from_secs(180), async {
            loop {
                let (status, detail) = self.production_check().await;
                if detail.contains(words) {
                    return (status, detail);
                }
                said = Some(detail);
                tokio::task::yield_now().await;
            }
        })
        .await;
        found.unwrap_or_else(|_| {
            panic!("gave up waiting for the producer to say {words:?}; the last said {said:?}")
        })
    }

    /// Turns privacy mode on and waits until the daemon has ended the work it had in hand, which is
    /// what a fence owes. It is a point of the daemon's own order to decide after: whatever it did
    /// about work that arrived before the fence has been done by then.
    async fn fence(&self) {
        assert!(self.set_privacy(true).await, "privacy mode is turned on");
        self.until(
            "the fence ended the work in hand",
            Self::every_attempt_ended,
        )
        .await;
    }

    /// Stops the daemon as its process ending would, and keeps the host tree.
    async fn stop(self) -> (kr_ipc::testing::TempHost, Served, Arc<HeldTimer>) {
        let Self {
            host,
            served,
            timer,
            controller,
            serving,
            ..
        } = self;
        for task in &serving {
            task.abort();
        }
        for task in serving {
            let _ = task.await;
        }
        drop(controller);
        (host, served, timer)
    }
}

/// Turns privacy mode on or off at the daemon listening at `endpoint`, as a person does.
async fn set_privacy_at(
    endpoint: &kr_ipc::paths::Endpoint,
    environment: kr_protocol::ids::EnvironmentId,
    enabled: bool,
) -> bool {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    client
        .mutate(
            Method::PrivacySet,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(environment),
            &PrivacySetParams { enabled },
        )
        .await
        .expect("the call reaches the daemon")
        .is_ok()
}

/// Where privacy mode stands at the daemon listening at `endpoint`, as `privacy.status` says.
async fn privacy_report_at(endpoint: &kr_ipc::paths::Endpoint) -> PrivacyReport {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    client
        .request(Method::PrivacyStatus, &PrivacyStatusParams {})
        .await
        .expect("the call reaches the daemon")
        .expect("privacy mode's report")
        .to_typed()
        .expect("decodes")
}

/// Asks the daemon at `endpoint` to delete the copy `privacy.status` lists under `reference`.
async fn delete_retained_at(
    endpoint: &kr_ipc::paths::Endpoint,
    environment: kr_protocol::ids::EnvironmentId,
    reference: &str,
) -> Result<PrivacyRetainedDeleteResult, ProtocolError> {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    client
        .mutate(
            Method::PrivacyRetainedDelete,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(environment),
            &PrivacyRetainedDeleteParams {
                reference: reference.to_owned(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .map(|value| value.to_typed().expect("a result of the declared shape"))
}

/// Writes the configuration document that selects `origin`, or one that selects nothing.
fn write_document(host: &kr_ipc::testing::TempHost, origin: Option<&str>) {
    write_document_selecting(host, origin, None);
}

/// Writes the configuration document that selects `storage` as the storage service and `voice` as
/// the voice broker, either of which may be none.
fn write_document_selecting(
    host: &kr_ipc::testing::TempHost,
    storage: Option<&str>,
    voice: Option<&str>,
) {
    let environment = host.environment();
    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.revision = 1;
    document.storage.origin =
        storage.map_or_else(Nullable::null, |origin| Nullable::some(origin.to_owned()));
    document.voice.broker_origin =
        voice.map_or_else(Nullable::null, |origin| Nullable::some(origin.to_owned()));
    let path = kr_worker::config::document_path(&environment);
    std::fs::create_dir_all(path.parent().expect("a state directory")).expect("the directory");
    kr_ipc::paths::write_owner_only_file(
        &path,
        kr_protocol::hostinfo::configuration::contents(&document).as_bytes(),
    )
    .expect("the document");
}

/// Writes the configuration document that selects `storage` as the storage service and follows the
/// proxy settings of the machine.
fn write_document_following_the_machine(host: &kr_ipc::testing::TempHost, storage: &str) {
    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.revision = 1;
    document.storage.origin = Nullable::some(storage.to_owned());
    document.network.platform_proxy = Nullable::some(true);
    let path = kr_worker::config::document_path(&host.environment());
    std::fs::create_dir_all(path.parent().expect("a state directory")).expect("the directory");
    kr_ipc::paths::write_owner_only_file(
        &path,
        kr_protocol::hostinfo::configuration::contents(&document).as_bytes(),
    )
    .expect("the document");
}

/// The proxy settings of a Mac that has a proxy auto-configuration script set, which a host does
/// not run: a host that follows them has no route to its services.
struct AScriptIsSet;

impl kr_controller::service::net::platform_proxy::PlatformSettings for AScriptIsSet {
    fn read(&self) -> kr_controller::service::net::platform_proxy::Reading {
        use kr_controller::service::net::platform_proxy::{MacOsSettings, Raw, Reading};
        Reading::Read(Raw::MacOs(MacOsSettings {
            pac_enable: Some(1),
            ..MacOsSettings::default()
        }))
    }
}

/// The proxy the host's document names when the host sits behind a login.
const PROXY: &str = "https://proxy.example:3128";

/// Writes the configuration document that selects `storage` as the storage service and names a
/// proxy, and keeps a login for that proxy in the file store the daemon reads.
fn write_document_behind_a_login(host: &kr_ipc::testing::TempHost, storage: &str) {
    let environment = host.environment();
    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.revision = 1;
    document.storage.origin = Nullable::some(storage.to_owned());
    document.network.proxy_url = Nullable::some(PROXY.to_owned());
    let path = kr_worker::config::document_path(&environment);
    std::fs::create_dir_all(path.parent().expect("a state directory")).expect("the directory");
    kr_ipc::paths::write_owner_only_file(
        &path,
        kr_protocol::hostinfo::configuration::contents(&document).as_bytes(),
    )
    .expect("the document");
    let store = open_store_in(&environment.secrets_dir())
        .expect("the store the daemon keeps its secrets in")
        .store;
    let name = kr_controller::service::net::proxy_login::item_name(host.environment_id())
        .expect("the item's name");
    store
        .set(
            &name,
            kr_controller::service::net::proxy_login::item_bytes(PROXY, b"user:password").expose(),
        )
        .expect("the item is kept");
}

/// Signs the host in as `token` says, before its daemon starts.
async fn sign_in(host: &kr_ipc::testing::TempHost, token: Token, origin: &str) {
    match token {
        Token::None => {}
        Token::Usable => {
            keep_sign_in(
                host,
                origin,
                TOKEN,
                &["openid", "voice", "backup.write"],
                3600,
            )
            .await;
        }
        Token::WithoutTheScope => {
            keep_sign_in(host, origin, TOKEN, &["openid", "voice"], 3600).await;
        }
        Token::NotRenewable => {
            keep_sign_in(host, origin, TOKEN, &["openid", "voice", "backup.write"], 0).await;
        }
    }
}

/// Keeps a sign-in in the secret store the daemon will open, as a finished browser sign-in leaves
/// one: the grant the service issued, and the service it was signed in at.
async fn keep_sign_in(
    host: &kr_ipc::testing::TempHost,
    origin: &str,
    access: &str,
    scopes: &[&str],
    expires_in_seconds: u64,
) -> HostAccount {
    let environment = host.environment();
    let store = open_store_in(&environment.secrets_dir()).expect("the daemon's secret store");
    let account = HostAccount::new(
        Arc::from(store.store),
        host.environment_id(),
        environment.runtime_root(),
        Ok(Service::at_origin(
            &GatewayOrigin::new(origin).expect("the service's origin"),
            Vec::new(),
            Outbound::Closed("this suite only keeps the grant it seeds".to_owned()),
        )),
        None,
    );
    account
        .keep_for_test(IssuedGrant {
            client: kr_client::services::account::Client::Desktop,
            access_token: AccountToken::new(access).expect("a token"),
            expires_in_seconds,
            refresh_token: RefreshToken::new("a-refresh-token").expect("a token"),
            scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
            subject: "account-1".to_owned(),
        })
        .await;
    account
}

/// Starts a daemon on `host`, whose carrier waits by `timer`, and serves its local socket.
async fn start_daemon(
    host: &kr_ipc::testing::TempHost,
    timer: Arc<HeldTimer>,
) -> (
    Arc<Controller>,
    kr_ipc::paths::Endpoint,
    Vec<tokio::task::JoinHandle<kr_controller::Result<()>>>,
) {
    start_daemon_on(host, timer, Clocks::system(), false).await
}

/// As [`start_daemon`], on the clocks given, over a service the owner runs when `owner_run`: the
/// daemon is then given no account service of the stand-in's origin, as a shipped daemon is not.
async fn start_daemon_on(
    host: &kr_ipc::testing::TempHost,
    timer: Arc<HeldTimer>,
    clocks: Clocks,
    owner_run: bool,
) -> (
    Arc<Controller>,
    kr_ipc::paths::Endpoint,
    Vec<tokio::task::JoinHandle<kr_controller::Result<()>>>,
) {
    let account_at = if owner_run {
        None
    } else {
        selected_origin_of(host)
    };
    let controller = try_start_controller_on(host, timer, account_at, clocks)
        .await
        .unwrap_or_else(|error| panic!("the daemon starts: {error}"));
    let endpoint = host
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let serving = vec![tokio::spawn(Arc::clone(&controller).serve_clients(
        Listener::bind(&endpoint).expect("binds the client endpoint"),
    ))];
    (controller, endpoint, serving)
}

/// The origin the service the host's document selects for storage is at, or else the voice broker,
/// which a suite stands the account service at as well, because the managed account service is the
/// one service a host presents its account token to.
fn selected_origin_of(host: &kr_ipc::testing::TempHost) -> Option<String> {
    let bytes = std::fs::read(kr_worker::config::document_path(&host.environment())).ok()?;
    let document = kr_protocol::hostinfo::configuration::load(Some(&bytes)).document?;
    document
        .storage
        .origin()
        .or_else(|| document.voice.broker_origin())
        .map(str::to_owned)
}

/// Starts a daemon on `host`, whose carrier waits by `timer` and whose account service is at
/// `account_at`, or says why it does not start.
async fn try_start_controller(
    host: &kr_ipc::testing::TempHost,
    timer: Arc<HeldTimer>,
    account_at: Option<String>,
) -> kr_controller::Result<Arc<Controller>> {
    try_start_controller_on(host, timer, account_at, Clocks::system()).await
}

/// As [`try_start_controller`], on the clocks given.
async fn try_start_controller_on(
    host: &kr_ipc::testing::TempHost,
    timer: Arc<HeldTimer>,
    account_at: Option<String>,
    clocks: Clocks,
) -> kr_controller::Result<Arc<Controller>> {
    let environment = host.environment();
    let environment_id = host.environment_id();
    environment.create().expect("the environment's directories");
    let secrets = environment.secrets_dir();
    kr_controller::testing::taken_over(|| {
        let secrets = secrets.clone();
        kr_controller::testing::with_account_origin(
            account_at.clone(),
            Controller::start_on_clocks_and_timer(
                ControllerSetup {
                    paths: environment.clone(),
                    environment_id,
                    identity: Box::new(move || {
                        let store = open_store_in(&secrets)
                            .expect("a secret store for the test environment");
                        Ok(
                            ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                                .expect("an identity"),
                        )
                    }),
                    secret_store: StoreSelection::File,
                    boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
                    supervisor: Box::new(NoWorkers),
                    worker_program: PathBuf::from("/nonexistent/kr-worker"),
                    build_id: build(),
                    release: "0".to_owned(),
                    shell_packages: None,
                    terminal: Box::new(kr_controller::supervision::NoTerminal),
                },
                clocks.clone(),
                Arc::clone(&timer) as Arc<dyn Timer>,
            ),
        )
    })
    .await
}

/// The writer key the daemon holds, read from the secret store it keeps in the host tree.
fn daemon_writer(host: &kr_ipc::testing::TempHost) -> AuthorisationKeyPair {
    let store =
        open_store_in(&host.environment().secrets_dir()).expect("the daemon's secret store");
    load_or_create_backup_writer(
        store.store.as_ref(),
        &kr_controller::service::net::device_key_scope(host.environment_id()),
    )
    .expect("the daemon's writer key")
}

/// The key the daemon's wraps are sent from: its stored-envelope device key, read from its own
/// file-backed secret store once the daemon has made it.
fn daemon_producer(host: &kr_ipc::testing::TempHost) -> StoredEnvelopeKeyPair {
    let store =
        open_store_in(&host.environment().secrets_dir()).expect("the daemon's secret store");
    kr_crypto::store::load_device_keys(
        store.store.as_ref(),
        &kr_controller::service::net::device_key_scope(host.environment_id()),
    )
    .expect("the device keys read")
    .expect("the daemon made its device keys")
    .stored_envelope
}

/// The owner's signed enrolment of `writer` as the writer of `archive`'s collection.
fn enrolment(
    owner: &AuthorisationKeyPair,
    writer: AuthorisationKey,
    archive: ArchiveId,
    revision: u64,
) -> BackupWriterRecord {
    let payload = BackupWriterRecordPayload {
        archive_id: archive,
        writer: TrustedWriter {
            writer_key_id: kr_crypto::keys::key_id(
                kr_protocol::pairing::KeyPurpose::Authorisation,
                writer.as_bytes(),
            ),
            signing_key: writer,
            enrolled_at_ms: TimestampMs::new(1_000),
        },
        writer_revision: BackupWriterRevision::new(revision),
        owner_key_id: owner.key_id(),
        enrolled_at_ms: TimestampMs::new(1_000),
    };
    let transcript = SigningTranscript::from_canonical_bytes(
        BACKUP_WRITER_DOMAIN,
        payload.signing_input().expect("an enrolment input"),
    )
    .expect("a transcript");
    let signature = sign(owner, &transcript).expect("a signature");
    BackupWriterRecord { payload, signature }
}

/// Seals one generation as `writer` would, and admits it to the daemon's outbox. The first
/// generation enrols the writer for the archive first.
fn admit(
    controller: &Controller,
    writer: &AuthorisationKeyPair,
    sealing: (&StoredEnvelopeKeyPair, &StoredEnvelopeKeyPair),
    archive: ArchiveId,
    generation: u64,
    objects: &[(u8, Vec<u8>)],
) -> (SealedArchive, Vec<StagedObject>) {
    seal_and_admit(
        controller,
        writer,
        sealing,
        archive,
        generation,
        objects,
        generation == 1,
    )
}

/// Seals one generation as `writer` would and admits it, enrolling the writer first when asked.
fn seal_and_admit(
    controller: &Controller,
    writer: &AuthorisationKeyPair,
    sealing: (&StoredEnvelopeKeyPair, &StoredEnvelopeKeyPair),
    archive: ArchiveId,
    generation: u64,
    objects: &[(u8, Vec<u8>)],
    enrolling: bool,
) -> (SealedArchive, Vec<StagedObject>) {
    let (sealed, staged) = seal_generation(writer, sealing, archive, generation, objects);
    let backup = controller.backup();
    let now = kr_ipc::now_ms();
    if enrolling {
        backup
            .enrol_writer(writer.key_id(), archive, now)
            .expect("the daemon enrols its own writer for the archive");
    }
    backup
        .admit(&sealed, &staged, writer.key_id(), now)
        .expect("the generation is admitted");
    (sealed, staged)
}

/// One generation as `writer` would seal it: the sealed archive and the objects it names.
fn seal_generation(
    writer: &AuthorisationKeyPair,
    (sender, device): (&StoredEnvelopeKeyPair, &StoredEnvelopeKeyPair),
    archive: ArchiveId,
    generation: u64,
    objects: &[(u8, Vec<u8>)],
) -> (SealedArchive, Vec<StagedObject>) {
    let staged: Vec<StagedObject> = objects
        .iter()
        .map(|(seed, plaintext)| {
            stage_object(
                &ObjectSource {
                    object_id: object_id(*seed),
                    filename: "notes.txt",
                    plaintext,
                },
                KeyRotation::INITIAL,
            )
            .expect("a staged object")
        })
        .collect();
    let mut recipients = ArchiveRecipients::new(CollectionKind::Owned);
    assert!(recipients.add(*device.public()));
    let sealed: SealedArchive = seal_archive(
        writer,
        sender,
        &recipients,
        &ArchivePlan {
            archive_id: archive,
            backup_generation: BackupGeneration::new(generation),
            owner_device_id: DeviceId::new(Uuid::from_bytes([0x33; 16])),
            // Each generation's manifest is an object of its own.
            manifest_object_id: object_id(
                0xf0 + u8::try_from(generation).expect("a small generation number"),
            ),
            created_at_ms: TimestampMs::new(1_700_000_000_000),
        },
        &staged,
    )
    .expect("a sealed archive");
    (sealed, staged)
}

/// 3 MiB of bytes that do not compress to nothing.
fn plaintext(length: usize) -> Vec<u8> {
    (0..length)
        .map(|at| u8::try_from((at * 31 + at / 251) % 251).expect("a byte"))
        .collect()
}

/// KR-REQ-17.14: a generation admitted to a running daemon is uploaded, published and recorded as
/// published through the clients the daemon holds for the storage service, and the doctor says the
/// service is reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_generation_admitted_to_a_running_daemon_reaches_the_service_and_settles() {
    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    rig.admit(1, &[(1, plaintext(3 * 1024 * 1024)), (2, plaintext(2048))]);

    rig.until("generation 1 is published", |rig| rig.published(1))
        .await;

    let web = rig.served.web();
    assert_eq!(web.generations(&archive_id().to_string()), vec![1]);
    assert_eq!(
        web.stored_objects(),
        3,
        "two objects and the encrypted manifest"
    );
    let (status, detail) = rig.storage_check().await;
    assert_eq!(status, DoctorStatus::Ok, "{detail}");
    assert!(detail.contains("backup storage is on"), "{detail}");
}

/// KR-REQ-20.07: an upload stopped part way goes on with the ciphertext already made. A daemon
/// stopped part way through an upload goes on at the next part when it starts again, sends no part
/// the service acknowledged, and what the service holds at the end is the ciphertext that was
/// admitted, byte for byte.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_restarted_part_way_through_an_upload_goes_on_at_the_next_part() {
    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    let web = Arc::clone(rig.served.web());
    // Three parts: 8 MiB, 8 MiB and what is left. The second is held open, so the first has been
    // acknowledged and the daemon is stopped while the second is on its way.
    web.fail(PART, 2, Moment::Hold);
    let (sealed, staged) = rig.admit(1, &[(1, plaintext(17 * 1024 * 1024))]);
    within("the second part is on its way", web.requests_reach(PART, 2)).await;

    let (host, served, timer) = rig.stop().await;
    web.release_held();

    let (controller, _, _serving) = start_daemon(&host, timer).await;
    let runtime = controller.backup_runtime().expect("a carrier");
    let mut passes = runtime.passes();
    within("generation 1 is published", async {
        loop {
            let published = controller
                .backup()
                .generation(archive_id(), BackupGeneration::new(1))
                .expect("the store reads")
                .is_some_and(|record| record.production == Production::Complete);
            if published {
                break;
            }
            passes.changed().await.expect("the carrier is running");
        }
    })
    .await;

    let parts = served.web().parts_sent();
    assert_eq!(
        parts,
        vec![1, 2, 2, 3, 1],
        "the object's part 1 once, its part 2 as it was held and again, its part 3 once, and then \
         the encrypted manifest's only part"
    );
    assert_eq!(served.web().generations(&archive_id().to_string()), vec![1]);

    // The carrier gives a finished generation's ciphertext back from its disk, so the comparison
    // is with the bytes the test admitted: the object the service put together from the parts sent
    // before the stop and the parts sent after it is that ciphertext, and so is the manifest.
    let held = |object: BackupObjectId| {
        served
            .web()
            .stored(&archive_id().to_string(), &object.to_string())
            .expect("the service holds the object")
    };
    for object in &staged {
        assert_eq!(held(object.object_id()), object.bytes());
    }
    assert_eq!(
        held(sealed.descriptor.encrypted_manifest.object_id),
        sealed.encrypted_manifest
    );
}

/// A publication the service acted on and whose answer was lost is found by asking the service,
/// and is not sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_publication_whose_answer_was_lost_is_found_by_the_fetch_and_not_sent_again() {
    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    let web = Arc::clone(rig.served.web());
    web.fail(MANIFEST, 1, Moment::After);
    rig.admit(1, &[(1, plaintext(2048))]);

    rig.until("generation 1 is published", |rig| rig.published(1))
        .await;

    let published = web
        .arrived()
        .iter()
        .filter(|request| request.body.get("publish").is_some())
        .count();
    assert_eq!(published, 1, "the publication was sent once");
    assert_eq!(web.generations(&archive_id().to_string()), vec![1]);
}

/// A short delay the service names to a request that is safe to repeat is waited out by the
/// carrier, which holds every question to it, and not by the client with a second send of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_short_delay_the_service_names_is_waited_out_by_the_carrier_and_not_by_the_client() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    let asked = web.requests_to(STATUS);
    // The enrolment's wake is spent before the work arrives, so the one pass that follows is the
    // admission's, and the wait it asks for is the first the timer holds.
    rig.enrol_the_writer_and_let_the_carrier_settle().await;
    web.fail(
        STATUS,
        1,
        Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(2),
        },
    );
    rig.admit_to_an_enrolled_archive(1, &[(1, plaintext(2048))]);
    let (waited, _) = within("the carrier waits out the delay", timer.next_wait()).await;

    assert!(
        waited >= Duration::from_secs(2),
        "the carrier waits out the delay the service named: {waited:?}"
    );
    assert_eq!(
        web.requests_to(STATUS),
        asked + 1,
        "nothing was sent inside the delay the service named"
    );
}

/// A publication the service turned back as an outcome it cannot say is not sent again blind: the
/// next look at the service asks whether it holds the generation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_publication_the_service_cannot_settle_is_asked_after_and_not_sent_again() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.enrol_the_writer_and_let_the_carrier_settle().await;
    web.fail(
        MANIFEST,
        1,
        Moment::Refuse {
            status: 504,
            code: "OUTCOME_UNKNOWN",
            retry_after_seconds: None,
        },
    );
    rig.admit_to_an_enrolled_archive(1, &[(1, plaintext(2048))]);
    let (_, first) = within("the first pass is held back", timer.next_wait()).await;
    let runtime = rig.controller.backup_runtime().expect("a carrier");
    let finished = *runtime.passes().borrow();
    first.notify_one();
    rig.until("the pass after it finishes", |_| {
        *runtime.passes().borrow() > finished
    })
    .await;

    let sent = |member: &str| {
        web.arrived()
            .iter()
            .filter(|request| request.body.get(member).is_some())
            .count()
    };
    assert_eq!(
        sent("publish"),
        1,
        "the publication the service could not settle was not sent again"
    );
    assert!(
        sent("fetch") >= 1,
        "the pass after it asked the service what it holds"
    );
    assert!(!rig.published(1));
}

/// The wait a daemon asks for after the service turned a request back, by what the refusal says.
///
/// One case each for the reactions: ask again no sooner than the service asked, ask again soon,
/// and wait for a person.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_waits_as_long_as_the_service_asked_and_a_person_is_waited_for() {
    enum Expect {
        AtLeast(Duration),
        AtMost(Duration),
        Exactly(Duration),
    }
    let cases: [(&str, &str, Moment, Expect); 6] = [
        (
            "rate limited, asking for a second",
            CREATE,
            Moment::Refuse {
                status: 429,
                code: "RATE_LIMITED",
                retry_after_seconds: Some(1),
            },
            Expect::AtLeast(Duration::from_secs(1)),
        ),
        (
            "unavailable, asking for five minutes",
            CREATE,
            Moment::Refuse {
                status: 503,
                code: "SERVICE_UNAVAILABLE",
                retry_after_seconds: Some(300),
            },
            Expect::AtLeast(Duration::from_secs(300)),
        ),
        (
            "a person's refusal that asks for a delay of nothing",
            CREATE,
            Moment::Refuse {
                status: 403,
                code: "FORBIDDEN",
                retry_after_seconds: Some(0),
            },
            Expect::Exactly(OPERATOR_CEILING),
        ),
        (
            "unavailable, asking for longer than any number of seconds could say",
            CREATE,
            Moment::Refuse {
                status: 503,
                code: "SERVICE_UNAVAILABLE",
                retry_after_seconds: Some(u64::MAX),
            },
            Expect::Exactly(LONGEST_DELAY),
        ),
        (
            "a fault of the service's own, naming no delay",
            CREATE,
            Moment::Refuse {
                status: 500,
                code: "INTERNAL",
                retry_after_seconds: None,
            },
            Expect::AtMost(Duration::from_secs(30)),
        ),
        (
            "the allowance is spent",
            CREATE,
            Moment::Refuse {
                status: 402,
                code: "QUOTA_EXHAUSTED",
                retry_after_seconds: None,
            },
            Expect::Exactly(OPERATOR_CEILING),
        ),
    ];
    for (name, path, refusal, expect) in cases {
        let timer = HeldTimer::held();
        let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
        let web = Arc::clone(rig.served.web());
        // The daemon's first look at the service, made when it starts, has been made.
        within("the first status read", web.requests_reach(STATUS, 1)).await;
        web.fail(path, 1, refusal);
        rig.admit(1, &[(1, plaintext(2048))]);

        let (waited, _) = within(name, timer.next_wait()).await;
        let a_persons = matches!(expect, Expect::Exactly(_));
        match expect {
            Expect::AtLeast(least) => assert!(waited >= least, "{name}: asked for {waited:?}"),
            Expect::AtMost(most) => assert!(waited <= most, "{name}: asked for {waited:?}"),
            Expect::Exactly(exactly) => assert_eq!(waited, exactly, "{name}"),
        }
        // A wait that a person's action ends is also ended by new work, which asks again at once,
        // so only a wait that holds the service off is one in which nothing can be published.
        if !a_persons {
            assert!(
                !rig.published(1),
                "{name}: nothing was published while the daemon waited"
            );
        }

        // When the wait ends the daemon asks again, the service answers, and the generation goes.
        timer.run_by_itself();
        rig.until("generation 1 is published", |rig| rig.published(1))
            .await;
    }
}

/// KR-REQ-17.48: a service with no managed capacity for a new backup collection says so with the
/// delay it asks for and the alternatives that still work, and `kr doctor` says it as a limit of
/// the service and not a fault of this host, in each of the three forms a list takes: every
/// alternative recognised, some, and none. A refusal for a fault, which names none, keeps the
/// fault's words. The daemon waits as it does for any delay, whichever words are said.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_17_48_a_service_with_no_capacity_for_a_new_collection_is_said_as_its_limit() {
    const OWN: &str = "A backup storage service that you run yourself.";
    const LIMIT: &str = "the service has no managed capacity for new backup collections now, which is a limit of the service and not a fault of this host";
    for (status, code, alternatives, ending) in [
        (
            429,
            "RATE_LIMITED",
            vec![OWN],
            Some(format!("Until then: {OWN}")),
        ),
        (
            503,
            "SERVICE_UNAVAILABLE",
            vec![OWN, "A path this version has never heard of."],
            Some(format!(
                "Until then: {OWN} The service named 1 more that this version cannot show."
            )),
        ),
        (
            503,
            "SERVICE_UNAVAILABLE",
            vec!["A path of its own.", "A second path of its own."],
            Some("The service named 2 that this version cannot show.".to_owned()),
        ),
        (503, "SERVICE_UNAVAILABLE", Vec::new(), None),
    ] {
        let timer = HeldTimer::held();
        let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
        let web = Arc::clone(rig.served.web());
        within("the first status read", web.requests_reach(STATUS, 1)).await;
        web.fail(CREATE, 1, short_budget(status, code, 600, &alternatives));
        rig.admit(1, &[(1, plaintext(2048))]);
        let (waited, _release) = within("the pass is held back", timer.next_wait()).await;
        assert!(
            waited >= Duration::from_secs(600),
            "the daemon waits out the delay whichever words are said: {waited:?}"
        );
        let (_, detail) = rig.storage_check().await;
        let remedy = rig.storage_remedy().await;
        match ending {
            Some(ending) => {
                assert!(detail.contains(LIMIT), "{detail}");
                assert!(detail.ends_with(&ending), "{detail}");
                assert_eq!(
                    detail.contains("Until then"),
                    ending.starts_with("Until then"),
                    "{detail}"
                );
                assert_eq!(remedy, "This host asks again by itself.");
            }
            None => {
                assert!(detail.contains("busy or unreachable"), "{detail}");
                assert!(!detail.contains(LIMIT), "{detail}");
                assert!(!detail.contains("Until then"), "{detail}");
                assert!(
                    remedy.contains("Check that the service is reachable"),
                    "{remedy}"
                );
            }
        }
    }
}

/// KR-REQ-17.48: when a line holds the service's limit twice, for a pass that was held back and for
/// a question that was turned back, and more clauses follow either, what the two named ends the
/// whole line, in one list, and no clause starts after a full stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_17_48_the_alternatives_end_the_storage_checks_whole_line_once() {
    const OWN: &str = "A backup storage service that you run yourself.";
    const HOST: &str = "A revocation made on the host itself, without the feed.";
    const LIMIT: &str = "the service has no managed capacity for new backup collections now, which is a limit of the service and not a fault of this host";
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    // The pass is held back with no delay, so that the check asks the service again: it asks
    // nothing of a service that asked to be left alone.
    web.fail(
        CREATE,
        1,
        short_budget(503, "SERVICE_UNAVAILABLE", 0, &[HOST]),
    );
    rig.admit(1, &[(1, plaintext(2048))]);
    within("the pass is held back", timer.next_wait()).await;
    web.fail(STATUS, 1, short_budget(429, "RATE_LIMITED", 600, &[OWN]));
    let (_, detail) = rig.storage_check().await;
    assert_eq!(detail.matches(LIMIT).count(), 2, "{detail}");
    assert!(detail.contains("the last pass took"), "{detail}");
    assert_eq!(detail.matches("Until then").count(), 1, "{detail}");
    assert!(
        detail.ends_with(&format!("Until then: {HOST} {OWN}")),
        "what either hold named, once, in the order the doctor lists them: {detail}"
    );
    assert!(!detail.contains(".;"), "{detail}");
}

/// A pass was held back by a fault that passes by itself, and then a question to the service is
/// turned back with something only a person can mend: whether the answer in hand says storage is on
/// or off, the doctor tells the person what to mend and not that the host asks again by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_status_turned_back_after_an_earlier_hold_is_told_for_what_a_person_must_mend() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    // A pass is held back by a fault of the service's own, which the host asks again about.
    web.fail(
        CREATE,
        1,
        Moment::Refuse {
            status: 500,
            code: "INTERNAL",
            retry_after_seconds: None,
        },
    );
    rig.admit(1, &[(1, plaintext(2048))]);
    within("the pass is held back", timer.next_wait()).await;
    let remedy = rig.storage_remedy().await;
    assert!(remedy.contains("asks again by itself"), "{remedy}");

    // The answer in hand says storage is on, and a later question is turned back for a cause only a
    // person can mend.
    let turned_back = || {
        web.fail(
            STATUS,
            1,
            Moment::Refuse {
                status: 402,
                code: "QUOTA_EXHAUSTED",
                retry_after_seconds: None,
            },
        );
    };
    turned_back();
    let remedy = rig.storage_remedy().await;
    assert!(remedy.contains("allowance"), "{remedy}");

    // The answer in hand says storage is off: that is the remedy until a later question is turned
    // back, and then the later fact decides.
    web.set_backup(false);
    let remedy = rig.storage_remedy().await;
    assert!(remedy.contains("Turn backup storage on"), "{remedy}");
    turned_back();
    let remedy = rig.storage_remedy().await;
    assert!(remedy.contains("allowance"), "{remedy}");
}

/// An account the service no longer knows is a thing only a person can mend, so the daemon waits for
/// one, and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_account_the_service_turns_away_is_waited_for_as_a_person() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    web.expire_token(TOKEN);
    rig.admit(1, &[(1, plaintext(2048))]);

    let (waited, _) = within("the account is turned away", timer.next_wait()).await;
    assert_eq!(waited, OPERATOR_CEILING);
    assert!(!rig.published(1));
    let (status, detail) = rig.storage_check().await;
    assert_eq!(status, DoctorStatus::Warning, "{detail}");
}

/// KR-REQ-10.02: a pass that the proxy's login stopped before any request was sent is waited out
/// by the carrier with no timer: it waits for work, a fence or a person, and the doctor says the
/// host waits for a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_the_proxy_login_stopped_is_waited_out_with_no_timer() {
    let timer = HeldTimer::held();
    let rig = Rig::start(
        Arrangement {
            behind_a_stopped_login: true,
            ..Arrangement::NORMAL
        },
        Arc::clone(&timer),
    )
    .await;
    let runtime = rig.controller.backup_runtime().expect("a carrier");
    let mut settled = runtime.waits_with_nothing_standing();
    rig.admit(1, &[(1, plaintext(2048))]);
    runtime.wake();
    tokio::select! {
        waited = within("a timer or a settled carrier", timer.next_wait()) => {
            panic!("the carrier set a timer for a stop that no timer mends: {waited:?}");
        }
        () = within("the carrier waits with nothing standing", async {
            settled.wait_for(|settled| *settled).await.expect("the carrier runs");
        }) => {}
    }
    assert!(!rig.published(1));
    assert_eq!(rig.served.web().requests_to(STATUS), 0, "nothing was sent");
    let (status, detail) = rig.storage_check().await;
    assert_eq!(status, DoctorStatus::Warning, "{detail}");
    assert!(
        detail.contains("backup waits until the host restarts"),
        "{detail}"
    );
}

/// While the service asks to be left alone, nothing is sent: work that arrives in the meantime
/// waits for the timer. A privacy fence does not wait for it, and does not end the service's
/// request either: the delay is still owed when the fence is lifted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn work_that_arrives_while_the_service_asked_for_quiet_waits_and_a_fence_does_not() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    web.fail(
        CREATE,
        1,
        Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(300),
        },
    );
    rig.admit(1, &[(1, plaintext(2048))]);
    let (waited, _) = within("the five minutes", timer.next_wait()).await;
    assert!(waited >= Duration::from_secs(300));
    let before = web.arrived().len();

    // More work is no reason to ask the service before it said. The daemon is asked to look, then a
    // fence is raised and answered, and only then is it known what the daemon did about the work.
    rig.admit(2, &[(3, plaintext(2048))]);
    rig.controller.backup_runtime().expect("a carrier").wake();
    rig.fence().await;
    assert_eq!(
        web.arrived().len(),
        before,
        "nothing was sent while the service asked for quiet, and the fence sent nothing"
    );
    assert!(web.generations(&archive_id().to_string()).is_empty());

    // The fence is lifted. What the service asked for is still owed.
    assert!(rig.set_privacy(false).await, "privacy mode is turned off");
    let (owed, _) = within("the rest of the five minutes", timer.next_wait()).await;
    assert_eq!(
        owed,
        Duration::from_secs(300),
        "the daemon owes what is left of the service's five minutes"
    );
    assert_eq!(web.arrived().len(), before, "and still sent nothing");
}

/// A service that asks to be left alone when the daemon starts, or when `kr doctor` asks, is left
/// alone by the carrier as well: the delay it named holds every question to it, whichever of them
/// asked first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delay_named_to_the_start_or_to_the_doctor_holds_the_carrier_too() {
    let busy = Moment::Refuse {
        status: 503,
        code: "SERVICE_UNAVAILABLE",
        retry_after_seconds: Some(600),
    };

    // At the start: the first question is turned back with a delay, so the carrier waits it out
    // before it asks again, with work queued or not.
    let timer = HeldTimer::held();
    let rig = Rig::start(
        Arrangement {
            first_status: Some(busy),
            ..Arrangement::NORMAL
        },
        Arc::clone(&timer),
    )
    .await;
    let web = Arc::clone(rig.served.web());
    let (waited, _) = tokio::select! {
        waited = within("the delay is waited out", timer.next_wait()) => waited,
        () = web.requests_reach(STATUS, 2) => panic!("the service was asked inside its delay"),
    };
    assert!(waited >= Duration::from_secs(600), "{waited:?}");
    rig.admit(1, &[(1, plaintext(2048))]);
    rig.controller.backup_runtime().expect("a carrier").wake();
    rig.fence().await;
    assert_eq!(
        web.requests_to(STATUS),
        1,
        "nothing more was asked inside the delay"
    );
    drop(rig);

    // At the doctor: the carrier is idle, a doctor read is turned back with a delay, and the work
    // that arrives afterwards is held by it.
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    web.fail(STATUS, 1, busy);
    let (status, detail) = rig.storage_check().await;
    assert_eq!(status, DoctorStatus::Warning, "{detail}");
    assert_eq!(web.requests_to(STATUS), 2);
    rig.admit(1, &[(1, plaintext(2048))]);
    let (waited, _) = tokio::select! {
        waited = within("the delay is waited out", timer.next_wait()) => waited,
        () = web.requests_reach(STATUS, 3) => panic!("the service was asked inside its delay"),
    };
    assert_eq!(waited, Duration::from_secs(600));
    rig.fence().await;
    assert_eq!(web.requests_to(STATUS), 2);
}

/// A refusal that only a person can mend does not hide a delay the service asked for in the same
/// pass: the daemon leaves the service alone for as long as it asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_a_person_must_mend_does_not_hide_the_delay_the_service_asked_for() {
    let timer = HeldTimer::held();
    let rig = Rig::start(
        Arrangement {
            enrolled: false,
            ..Arrangement::NORMAL
        },
        Arc::clone(&timer),
    )
    .await;
    let web = Arc::clone(rig.served.web());
    // The publication is refused because nobody enrolled the writer; the question the daemon asks
    // next, what the service holds, is turned back with a delay.
    web.fail(
        MANIFEST,
        2,
        Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(600),
        },
    );
    rig.admit(1, &[(1, plaintext(2048))]);
    let (waited, _) = within("the publication is refused", timer.next_wait()).await;
    assert!(
        waited >= Duration::from_secs(600),
        "the service asked for ten minutes and the daemon waited {waited:?}"
    );
    rig.fence().await;
}

/// A service that answers `NOT_FOUND` to a part has lost the upload: the daemon forgets it and
/// creates the object again. One that answers `FORBIDDEN` to a part has closed it, and so has one
/// whose storage did not confirm the write of a part: the daemon abandons the upload and creates it
/// again. None of them needs a person.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_the_service_lost_or_closed_is_made_again() {
    for (name, moment, aborts) in [
        ("the service holds none of it", Moment::UploadsLost, 0),
        (
            "storage did not confirm the write of the part, so the service closed the upload",
            Moment::PartWriteFails,
            1,
        ),
        (
            "the service refused the part as not permitted",
            Moment::Refuse {
                status: 403,
                code: "FORBIDDEN",
                retry_after_seconds: None,
            },
            1,
        ),
    ] {
        let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
        let web = Arc::clone(rig.served.web());
        web.fail(PART, 1, moment);
        rig.admit(1, &[(1, plaintext(2048))]);
        rig.until("generation 1 is published", |rig| rig.published(1))
            .await;
        // The object and the encrypted manifest are two uploads, and the first was made twice.
        assert_eq!(web.requests_to(CREATE), 3, "{name}");
        assert_eq!(web.requests_to(ABORT), aborts, "{name}");
    }
}

/// A collection the owner deleted from the account console takes nothing again: the attempt stops
/// and the daemon asks for nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deleted_collection_stops_the_attempt() {
    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    let web = Arc::clone(rig.served.web());
    web.delete_collection(&archive_id().to_string());
    rig.admit(1, &[(1, plaintext(2048))]);
    rig.until("the attempt stopped", |rig| {
        rig.controller
            .backup()
            .attempts()
            .expect("the store reads")
            .iter()
            .all(|attempt| attempt.status == kr_controller::backup::store::AttemptStatus::Terminal)
    })
    .await;
    assert!(
        !rig.published(1),
        "nothing was published to a collection that takes nothing"
    );
    assert!(web.generations(&archive_id().to_string()).is_empty());
}

/// A writer the owner has not enrolled is refused its publication every time, and the daemon asks
/// again only when a person can have acted. It says what is wrong while it waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_writer_nobody_enrolled_is_asked_for_again_only_as_a_person_can_act() {
    let timer = HeldTimer::held();
    let rig = Rig::start(
        Arrangement {
            enrolled: false,
            ..Arrangement::NORMAL
        },
        Arc::clone(&timer),
    )
    .await;
    rig.admit(1, &[(1, plaintext(2048))]);

    let (waited, _) = within("the publication is refused", timer.next_wait()).await;
    assert_eq!(waited, OPERATOR_CEILING);
    assert!(!rig.published(1));

    // The service says backup storage is on, and the doctor still does not say all is well: the
    // publication was refused, and the writer is the thing to enrol.
    let (status, detail) = rig.storage_check().await;
    assert_eq!(status, DoctorStatus::Warning, "{detail}");
    assert!(detail.contains("enrolled"), "{detail}");
    let (status_again, _) = rig.storage_check().await;
    assert_eq!(
        status_again,
        DoctorStatus::Warning,
        "a second look at the service does not clear what the last pass met"
    );
    // A pass that is turned back at its first question does no work, so it does not clear what
    // the pass before it met either.
    let asked = rig.served.web().requests_to(STATUS);
    rig.served.web().fail(
        STATUS,
        1,
        Moment::Refuse {
            status: 500,
            code: "INTERNAL",
            retry_after_seconds: None,
        },
    );
    rig.controller.backup_runtime().expect("a carrier").wake();
    within(
        "the pass asks about backup storage",
        rig.served.web().requests_reach(STATUS, asked + 1),
    )
    .await;
    within("the doctor says the last pass was turned back", async {
        loop {
            let (status, detail) = rig.storage_check().await;
            assert_eq!(status, DoctorStatus::Warning, "{detail}");
            assert!(detail.contains("enrolled"), "{detail}");
            if detail.contains("could not be asked") {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;

    // A later question turned back for another cause only a person can mend is the newer fact, and
    // the remedy is the one it needs and not the one the pass before it asked for.
    rig.served.web().fail(
        STATUS,
        1,
        Moment::Refuse {
            status: 402,
            code: "QUOTA_EXHAUSTED",
            retry_after_seconds: None,
        },
    );
    let remedy = rig.storage_remedy().await;
    assert!(remedy.contains("allowance"), "{remedy}");

    // The owner enrols the writer, and the next look at the service publishes.
    rig.owner_enrols_the_writer().await;
    timer.run_by_itself();
    rig.until("generation 1 is published", |rig| rig.published(1))
        .await;
    assert!(
        timer
            .asked_for()
            .iter()
            .all(|waited| *waited == OPERATOR_CEILING || *waited <= Duration::from_secs(30)),
        "every wait before the enrolment was the one a person is waited for, or the short one \
         after the service failed: {:?}",
        timer.asked_for()
    );
    let (status, detail) = rig.storage_check().await;
    assert_eq!(status, DoctorStatus::Ok, "{detail}");
}

/// No request carrying an account leaves the host with a token that is not usable, and one that is
/// usable does. The doctor says which sign-in the host holds and that signing in again is the
/// remedy, as it must for a host that selected storage after it signed in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_that_is_not_usable_never_leaves_the_host() {
    for (token, said) in [
        (Token::None, "no account is signed in"),
        (Token::WithoutTheScope, "lacks the backup.write scope"),
        (Token::NotRenewable, "could not renew the token"),
    ] {
        let timer = HeldTimer::held();
        let rig = Rig::start(
            Arrangement {
                token,
                ..Arrangement::NORMAL
            },
            Arc::clone(&timer),
        )
        .await;
        rig.admit(1, &[(1, plaintext(2048))]);
        let web = Arc::clone(rig.served.web());
        let (waited, _release) = tokio::select! {
            waited = within("the token is looked at again", timer.next_wait()) => waited,
            () = web.requests_reach(STATUS, 1) => panic!("{token:?}: the host asked the service"),
        };
        assert_eq!(waited, TOKEN_CHECK, "{token:?}");
        let sent: Vec<_> = rig
            .served
            .web()
            .arrived()
            .into_iter()
            .filter(|request| request.token.is_some())
            .collect();
        assert!(
            sent.is_empty(),
            "{token:?}: a token left the host: {sent:?}"
        );
        let (status, detail) = rig.storage_check().await;
        assert_eq!(status, DoctorStatus::Warning, "{token:?}");
        assert!(detail.contains(said), "{token:?}: {detail}");
        let remedy = rig.storage_remedy().await;
        assert!(remedy.contains("kr account sign-in"), "{token:?}: {remedy}");
    }

    // The control: with a usable token the same work goes, and every request that carries an
    // account carries that token.
    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    rig.admit(1, &[(1, plaintext(2048))]);
    rig.until("generation 1 is published", |rig| rig.published(1))
        .await;
    assert!(
        rig.served
            .web()
            .arrived()
            .iter()
            .any(|request| request.token.as_deref() == Some(TOKEN))
    );
}

/// KR-REQ-24.28 and KR-ACC-033: a privacy fence raised while a part is on its way ends the upload
/// at the service and publishes nothing, and the daemon does not wait out a delay to do it. The
/// part already on the wire is awaited and not recalled: the upload is abandoned when it answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn privacy_mode_turned_on_while_a_part_is_on_its_way_abandons_the_upload_and_publishes_nothing()
 {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    web.fail(PART, 1, Moment::Hold);
    rig.admit(1, &[(1, plaintext(2048))]);
    within("the part is on its way", web.requests_reach(PART, 1)).await;

    let mut client = LocalClient::connect(&rig.client_endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let set = client
        .mutate(
            Method::PrivacySet,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(rig.host.environment_id()),
            &PrivacySetParams { enabled: true },
        )
        .await
        .expect("the call reaches the daemon");
    assert!(set.is_ok(), "privacy mode is turned on: {set:?}");
    // The service lets the connection go with no answer. The daemon, which has not been told that
    // the timer ended, still ends the upload, because a fence is not a thing it waits out.
    web.release_held();
    within("the upload is abandoned", web.requests_reach(ABORT, 1)).await;
    assert!(web.generations(&archive_id().to_string()).is_empty());
}

/// A service that holds a connection open and never answers holds one task of the daemon. The
/// daemon goes on answering its local socket, and stops when it is stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_that_never_answers_holds_one_task_and_not_the_daemon() {
    let host = kr_ipc::testing::TempHost::create();
    let served = serve().await;
    served.web().set_backup(true);
    write_document(&host, Some(served.origin()));
    sign_in(&host, Token::Usable, served.origin()).await;
    served.web().fail(STATUS, 1, Moment::Hold);
    let (controller, endpoint, serving) = start_daemon(&host, HeldTimer::held()).await;
    within(
        "the daemon's first look at the service is held",
        served.web().requests_reach(STATUS, 1),
    )
    .await;

    let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let result: HostDoctorResult = client
        .request(Method::HostDoctor, &())
        .await
        .expect("the call reaches the daemon")
        .expect("host.doctor is served on the local socket")
        .to_typed()
        .expect("a result of the declared shape");
    assert!(
        result
            .checks
            .iter()
            .any(|check| check.id() == "managed-storage")
    );

    // The local connection is let go as well, because a daemon is kept alive by every connection
    // it serves.
    drop(client);
    for task in &serving {
        task.abort();
    }
    for task in serving {
        let _ = task.await;
    }
    drop(controller);
    // The environment is free again, so a daemon starts on it: the held exchange did not keep the
    // first one alive.
    let (second, _, _serving) = start_daemon(&host, HeldTimer::held()).await;
    drop(second);
}

/// A publication left unanswered when the daemon stopped is asked about when it starts, for as
/// long as the settle budget allows. A service that does not say in time does not hold the start:
/// the generation is recorded as one this host cannot establish.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_that_does_not_say_what_became_of_a_publication_does_not_hold_the_start() {
    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    let web = Arc::clone(rig.served.web());
    // The publication reaches the service and is held there, never answered.
    web.fail(MANIFEST, 1, Moment::Hold);
    rig.admit(1, &[(1, plaintext(2048))]);
    within(
        "the publication is on its way",
        web.requests_reach(MANIFEST, 2),
    )
    .await;
    let (host, served, _) = rig.stop().await;
    // And the question the next start asks about it is held as well. The carrier's own first
    // question is held too, so that nothing it does can reach the count below before the start
    // returns.
    served.web().release_held();
    served.web().fail(MANIFEST, 1, Moment::Hold);
    served.web().fail(STATUS, 1, Moment::Hold);

    let (controller, _, _serving) = start_daemon(&host, HeldTimer::held()).await;
    assert_eq!(
        served.web().requests_to(MANIFEST),
        3,
        "the enrolment, the publication and the question the start asked about it"
    );
    let record = controller
        .backup()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("the store reads")
        .expect("the generation");
    assert_eq!(
        record.remote,
        Remote::Unknown,
        "the daemon started while the service had not said"
    );
}

/// The ciphertext of a published generation is given back by the carrier's own pass, whether or not
/// the production pass that admitted it has ended: what releases it reads the store, and the pass's
/// lease is not in it. The test keeps the pass's lease while the carrier, woken by the admission,
/// carries the generation, and the timer holds every wait and nothing else wakes the carrier, so
/// that only the iteration that published the generation can have given the ciphertext back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ciphertext_of_a_published_generation_is_given_back_while_the_pass_that_admitted_it_still_runs()
 {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    within(
        "the first status read",
        rig.served.web().requests_reach(STATUS, 1),
    )
    .await;
    rig.enrol_the_writer_and_let_the_carrier_settle().await;

    let backup = rig.controller.backup();
    let generation = BackupGeneration::new(1);
    let lease = backup.begin_production().expect("a lease");
    let (sealed, staged) = seal_generation(
        &rig.writer,
        (&rig.sender, &rig.device),
        archive_id(),
        1,
        &[(1, plaintext(2048))],
    );
    for member in &staged {
        lease
            .stage(archive_id(), generation, member.object_id(), member.bytes())
            .expect("a member is staged");
    }
    lease
        .stage(
            archive_id(),
            generation,
            sealed.descriptor.encrypted_manifest.object_id,
            &sealed.encrypted_manifest,
        )
        .expect("the manifest is staged");
    backup
        .admit_produced(
            &lease,
            &sealed,
            &staged,
            rig.writer.key_id(),
            MadeFrom {
                fingerprint: kr_protocol::scalars::Digest256::from_bytes([9; 32]),
                unreadable: Vec::new(),
            },
            kr_ipc::now_ms(),
        )
        .expect("the generation is admitted");

    assert!(backup.production_running(), "the pass has not ended");
    // The carrier gives the ciphertext back in the iteration that published it. Nothing wakes it
    // again, and the timer holds its waits, so a ciphertext still on the disk after that iteration
    // would stay there.
    rig.until(
        "the published generation's ciphertext is given back",
        |rig| rig.published(1) && !backup.holds_finished_ciphertext().expect("a read"),
    )
    .await;
    assert!(
        backup.production_running(),
        "the ciphertext was given back while the pass still held its lease"
    );
    drop(lease);
    assert!(!backup.production_running());
}

/// A carrier woken inside a delay waits only for what is left of it: the delay is counted from when
/// the service named it and not from when the carrier looks again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_woken_carrier_waits_only_for_what_is_left_of_a_delay() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    // The enrolment and the admission each wake the carrier. If the second came while the first
    // wake's pass was looking at the work, the carrier would look again at once, inside the delay
    // and before the clock below has moved, and ask for the whole delay a second time; it would
    // then wait that out without listening for work, and the wake this test is about would have
    // nothing to wake. So the enrolment's pass ends before the work is admitted.
    rig.enrol_the_writer_and_let_the_carrier_settle().await;
    // Something only a person can mend, and a delay longer than the five minutes a person is given.
    web.fail(
        CREATE,
        1,
        Moment::Refuse {
            status: 403,
            code: "FORBIDDEN",
            retry_after_seconds: Some(600),
        },
    );
    rig.admit_to_an_enrolled_archive(1, &[(1, plaintext(2048))]);
    let (waited, _) = within("the refusal", timer.next_wait()).await;
    assert_eq!(waited, Duration::from_secs(600));

    // A hundred seconds go by, and new work wakes the carrier. It looks, finds the service still
    // asked to be left alone, and waits the rest.
    timer.advance(Duration::from_secs(100));
    rig.admit(2, &[(3, plaintext(2048))]);
    let (left, _) = within("the rest of the delay", timer.next_wait()).await;
    assert_eq!(left, Duration::from_secs(500));
    assert!(!rig.published(1));
}

/// A request that is on its way when the service asks `kr doctor` to leave it alone does not make
/// another inside the delay: the refusal it meets is kept for the next pass, and the question about
/// what the service holds is not put.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_met_inside_a_delay_does_not_send_the_question_that_follows_it() {
    let timer = HeldTimer::held();
    let rig = Rig::start(
        Arrangement {
            enrolled: false,
            ..Arrangement::NORMAL
        },
        Arc::clone(&timer),
    )
    .await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    // The publication is slow to be refused, and while it is on its way the doctor is told to wait.
    web.fail(MANIFEST, 1, Moment::Slow);
    rig.admit(1, &[(1, plaintext(2048))]);
    within(
        "the publication is on its way",
        web.requests_reach(MANIFEST, 1),
    )
    .await;
    web.fail(
        STATUS,
        1,
        Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(600),
        },
    );
    let (status, detail) = rig.storage_check().await;
    assert_eq!(status, DoctorStatus::Warning, "{detail}");

    web.release_held();
    let (waited, _) = within("the publication is refused", timer.next_wait()).await;
    assert_eq!(waited, Duration::from_secs(600));
    assert_eq!(
        web.requests_to(MANIFEST),
        1,
        "the question about what the service holds was not sent inside the delay"
    );
    let (status, detail) = rig.storage_check().await;
    assert_eq!(status, DoctorStatus::Warning, "{detail}");
    assert!(detail.contains("enrolled"), "{detail}");
}

/// A service that turns the start's question about an earlier publication back with a delay is left
/// alone for that long: the daemon starts, and its first question about backup storage waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delay_named_to_the_start_about_an_earlier_publication_binds_the_first_pass() {
    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    let web = Arc::clone(rig.served.web());
    web.fail(MANIFEST, 1, Moment::Hold);
    rig.admit(1, &[(1, plaintext(2048))]);
    within(
        "the publication is on its way",
        web.requests_reach(MANIFEST, 2),
    )
    .await;
    let (host, served, _) = rig.stop().await;
    served.web().release_held();
    served.web().fail(
        MANIFEST,
        1,
        Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(600),
        },
    );
    let asked_before = served.web().requests_to(STATUS);

    let timer = HeldTimer::held();
    let (controller, _, _serving) = start_daemon(&host, Arc::clone(&timer)).await;
    let (waited, _) = within("the delay is waited out", timer.next_wait()).await;
    assert_eq!(waited, Duration::from_secs(600));
    // The daemon asks the timer in place of asking the service, so nothing was asked of it.
    assert_eq!(
        served.web().requests_to(STATUS),
        asked_before,
        "the service was asked about backup storage inside its delay"
    );
    drop(controller);
}

/// A delay named to `kr doctor` while a part is on its way holds back what the daemon would send
/// next: the next part of the object and the next generation's upload.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delay_named_to_the_doctor_in_the_middle_of_an_upload_holds_what_comes_next() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    // Three parts, and a second generation behind them. The second part is slow to be answered, so
    // the first has been acknowledged and the daemon waits for the second.
    web.fail(PART, 2, Moment::Slow);
    rig.admit(1, &[(1, plaintext(17 * 1024 * 1024))]);
    rig.admit(2, &[(3, plaintext(2048))]);
    within("the second part is on its way", web.requests_reach(PART, 2)).await;

    web.fail(
        STATUS,
        1,
        Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(600),
        },
    );
    let (status, detail) = rig.storage_check().await;
    assert_eq!(status, DoctorStatus::Warning, "{detail}");
    // The part is answered. The daemon then asks the timer what to wait, and in doing so has sent
    // neither the third part nor anything of the second generation.
    web.release_held();
    let (waited, _) = within("the daemon waits", timer.next_wait()).await;
    assert_eq!(waited, Duration::from_secs(600));
    assert_eq!(
        web.requests_to(PART),
        2,
        "no part was sent inside the delay"
    );
    assert_eq!(
        web.requests_to(CREATE),
        1,
        "no upload was begun inside the delay"
    );

    // When the delay has passed, the work goes on until both generations are published.
    timer.run_by_itself();
    rig.until("both generations are published", |rig| {
        rig.published(1) && rig.published(2)
    })
    .await;
}

/// A delay named to `kr doctor` while a part is on its way, and a sign-in made while that part is
/// on its way, still hold back what the daemon would send next, and the doctor still says so: the
/// pass ends under another grant than it began under, and the delay is the service's whichever grant
/// asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delay_the_service_names_stands_when_the_host_signs_in_again_during_the_pass() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    web.fail(PART, 2, Moment::Slow);
    rig.admit(1, &[(1, plaintext(17 * 1024 * 1024))]);
    within("the second part is on its way", web.requests_reach(PART, 2)).await;

    web.fail(
        STATUS,
        1,
        Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(600),
        },
    );
    let (status, detail) = rig.storage_check().await;
    assert_eq!(status, DoctorStatus::Warning, "{detail}");
    rig.sign_in_again().await;
    web.release_held();
    // The pass ended under another grant, so the carrier looks again soon, and finds the delay
    // still owed and sends nothing inside it.
    let (waited, release) = within("the daemon looks again", timer.next_wait()).await;
    assert_eq!(waited, TOKEN_CHECK);
    let (status, detail) = rig.storage_check().await;
    assert_eq!(
        status,
        DoctorStatus::Warning,
        "the doctor says the delay is owed: {detail}"
    );
    release.notify_one();
    let (waited, _) = within("the daemon waits out the delay", timer.next_wait()).await;
    assert!(
        waited > Duration::from_secs(500) && waited <= Duration::from_secs(600),
        "{waited:?}"
    );
    assert_eq!(
        web.requests_to(PART),
        2,
        "no part was sent inside the delay"
    );
}

/// A part the service turns back with a delay, in a pass during which the host signs in again,
/// holds the carrier for the delay: the sign-in costs a short look again and the doctor says the
/// service asked to be left alone, not that all is well.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_part_turned_back_with_a_delay_in_a_pass_that_spans_a_sign_in_holds_the_carrier() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    rig.enrol_the_writer_and_let_the_carrier_settle().await;
    web.fail(CREATE, 1, Moment::Slow);
    rig.admit_to_an_enrolled_archive(1, &[(1, plaintext(2048))]);
    within("the upload is being begun", web.requests_reach(CREATE, 1)).await;
    rig.sign_in_again().await;
    web.fail(
        PART,
        1,
        Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(600),
        },
    );
    web.release_held();
    let (waited, release) = within("the daemon looks again", timer.next_wait()).await;
    assert_eq!(
        waited, TOKEN_CHECK,
        "a pass that spans a sign-in is looked at again soon"
    );
    let (status, detail) = rig.storage_check().await;
    assert_eq!(status, DoctorStatus::Warning, "{detail}");
    assert_eq!(web.requests_to(PART), 1, "the part was sent once");

    // The look again finds the delay still owed and sends nothing inside it.
    release.notify_one();
    let (waited, _) = within("the daemon waits out the delay", timer.next_wait()).await;
    assert!(
        waited > Duration::from_secs(500) && waited <= Duration::from_secs(600),
        "{waited:?}"
    );
    assert_eq!(
        web.requests_to(PART),
        1,
        "no part was sent inside the delay"
    );
}

/// A publication left unanswered when the daemon stopped, which the service holds, is found when the
/// daemon starts and the generation ends complete, whatever account token the host holds then: the
/// question carries no token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_daemon_finds_the_publication_the_service_holds_whatever_its_token_is() {
    for token in [Token::Usable, Token::NotRenewable] {
        let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
        let web = Arc::clone(rig.served.web());
        // The publication reaches the service and its answer is lost. The question the daemon asks
        // next, what the service holds, is held, so the daemon stops with the publication
        // unanswered.
        web.fail(MANIFEST, 1, Moment::After);
        web.fail(MANIFEST, 2, Moment::Hold);
        rig.admit(1, &[(1, plaintext(2048))]);
        within(
            "the daemon asks what the service holds",
            web.requests_reach(MANIFEST, 3),
        )
        .await;
        assert_eq!(web.generations(&archive_id().to_string()), vec![1]);
        let (host, served, _) = rig.stop().await;
        served.web().release_held();
        sign_in(&host, token, served.origin()).await;
        let before = served.web().arrived().len();

        let (controller, _, _serving) = start_daemon(&host, HeldTimer::held()).await;
        let record = controller
            .backup()
            .generation(archive_id(), BackupGeneration::new(1))
            .expect("the store reads")
            .expect("the generation");
        assert_eq!(
            (record.production, record.remote),
            (Production::Complete, Remote::Published),
            "{token:?}: the start found the publication the service holds"
        );
        let arrived = served.web().arrived();
        assert!(
            arrived[before..]
                .iter()
                .filter(|request| request.path == MANIFEST)
                .all(|request| request.token.is_none()),
            "{token:?}: the question about the publication carries no account token"
        );
        assert_eq!(
            arrived
                .iter()
                .filter(|request| request.body.get("publish").is_some())
                .count(),
            1,
            "{token:?}: the publication was sent once and not again"
        );
    }
}

/// KR-REQ-24.28 and KR-ACC-033: privacy mode ends the work in hand and can be turned off again,
/// whatever account token the host holds when the fence comes: a request the host cannot sign in for is not sent, and the work it
/// would have ended ends without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_cleanup_privacy_mode_owes_ends_the_work_in_hand_whatever_the_token_is() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    // The upload is created, and the service turns its first part back and asks to be left alone.
    web.fail(
        PART,
        1,
        Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(600),
        },
    );
    rig.admit(1, &[(1, plaintext(2048))]);
    let (waited, _) = within("the part is turned back", timer.next_wait()).await;
    assert!(waited >= Duration::from_secs(600), "{waited:?}");

    // The host is signed in again with a grant that lacks the scope, with a token of its own, so
    // the token it held stops being usable, and then privacy mode is turned on.
    rig.controller
        .host_account()
        .keep_for_test(IssuedGrant {
            client: kr_client::services::account::Client::Desktop,
            access_token: AccountToken::new("a-token-without-the-scope").expect("a token"),
            expires_in_seconds: 3600,
            refresh_token: RefreshToken::new("a-refresh-token").expect("a token"),
            scopes: vec!["openid".to_owned(), "voice".to_owned()],
            subject: "account-1".to_owned(),
        })
        .await;
    rig.fence().await;
    assert!(
        web.arrived()
            .iter()
            .all(|request| request.token.as_deref() != Some("a-token-without-the-scope")),
        "nothing left the host with a token it could not use"
    );

    // What the abandonment was turned back for was the host's own token and not a thing at the
    // service. The person signs in again with a usable grant, and the doctor does not go on blaming
    // the writer key or the service for it.
    rig.sign_in_again().await;
    let (status, detail) = rig.storage_check().await;
    assert_eq!(status, DoctorStatus::Ok, "{detail}");

    // Nothing is left owed, so privacy mode turns off.
    assert!(
        rig.set_privacy(false).await,
        "privacy mode is turned off once its cleanup is done"
    );
}

/// The sign-in asks for the scope of each service the host presents its account to and no other:
/// backup storage where the document selects a storage service, voice where the broker is the
/// account service. A broker at another origin is asked for nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_asks_for_the_scope_of_each_service_the_host_presents_its_account_to() {
    for (storage, voice, backup, voice_scope) in [
        (Some(true), None, true, false),
        (None, Some(true), false, true),
        (Some(true), Some(true), true, true),
        (Some(true), Some(false), true, false),
    ] {
        let host = kr_ipc::testing::TempHost::create();
        let served = serve().await;
        let origin = served.origin();
        let broker = |at_the_account: bool| {
            if at_the_account {
                origin
            } else {
                "https://elsewhere.example"
            }
        };
        write_document_selecting(&host, storage.map(|_| origin), voice.map(broker));
        let (controller, endpoint, _serving) = start_daemon(&host, HeldTimer::held()).await;
        controller
            .host_account()
            .listen_on("127.0.0.1:0".parse().expect("an address"));
        let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects");
        client
            .mutate(
                Method::AccountSignIn,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id()),
                &AccountSignInParams {},
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the daemon starts the sign-in");
        let report: AccountReport = client
            .request(Method::AccountStatus, &AccountStatusParams {})
            .await
            .expect("the call reaches the daemon")
            .expect("the daemon reports")
            .to_typed()
            .expect("a report");
        let AccountState::WaitingForBrowser { authorise_url, .. } = report.state else {
            panic!("a sign-in is waiting for the browser: {:?}", report.state);
        };
        let asked: Vec<String> = url::Url::parse(&authorise_url)
            .expect("an address")
            .query_pairs()
            .find(|(name, _)| name == "scope")
            .map(|(_, value)| value.split(' ').map(str::to_owned).collect())
            .expect("the sign-in names its scopes");
        let case = format!("storage {storage:?}, voice {voice:?}: {asked:?}");
        assert_eq!(
            asked.iter().any(|scope| scope == "backup.write"),
            backup,
            "{case}"
        );
        assert_eq!(
            asked.iter().any(|scope| scope == "voice"),
            voice_scope,
            "{case}"
        );
    }
}

/// The account token goes to the account service and to no other: a call to a service at another
/// origin is refused one, whatever the account holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_account_token_is_handed_to_the_account_service_and_to_no_other() {
    let host = kr_ipc::testing::TempHost::create();
    let served = serve().await;
    let account = keep_sign_in(
        &host,
        served.origin(),
        TOKEN,
        &["openid", "voice", "backup.write"],
        3600,
    )
    .await;
    account
        .tokens_for(served.origin())
        .token("backup.write")
        .await
        .expect("the account service is handed the token");
    account
        .tokens_for("https://elsewhere.example")
        .token("backup.write")
        .await
        .expect_err("another service is handed none");
}

/// A host whose document selects no storage service reaches none, and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_selects_no_storage_service_contacts_none() {
    let rig = Rig::start(
        Arrangement {
            selects_the_service: false,
            enrolled: false,
            ..Arrangement::NORMAL
        },
        HeldTimer::automatic(),
    )
    .await;
    assert!(rig.controller.backup_runtime().is_none());
    let (status, _) = rig.storage_check().await;
    assert_eq!(status, DoctorStatus::NotApplicable);
    assert!(rig.served.web().arrived().is_empty());
}

/// A daemon this test started from its own copy of the program, killed when the guard goes.
#[cfg(unix)]
struct Daemon(Option<std::process::Child>);

#[cfg(unix)]
impl Drop for Daemon {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        if let Ok(pid) = i32::try_from(child.id())
            && let Some(pid) = rustix::process::Pid::from_raw(pid)
        {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
        let _ = child.wait();
    }
}

/// The daemon a person runs, started from a copy of the program on the internal disk with a storage
/// service in its configuration document and a sign-in the service issued, asks that service about
/// backup storage as it starts and says so in `kr doctor`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_a_person_runs_reaches_the_storage_service_it_selects() {
    use std::path::Path;

    let host = kr_ipc::testing::TempHost::create();
    let served = serve().await;
    served.web().set_backup(true);
    write_document(&host, Some(served.origin()));
    sign_in(&host, Token::Usable, served.origin()).await;
    let program = host.root().join("kr-controller");
    kr_ipc::testing::place_program(Path::new(env!("CARGO_BIN_EXE_kr-controller")), &program);
    let log_path = host.root().join("daemon.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .expect("opens the daemon's log");
    let mut child = std::process::Command::new(&program)
        // On the internal disk, never the checkout: a copied program is a new one to the
        // operating system's privacy rules.
        .current_dir(host.root())
        .arg("--runtime-dir")
        .arg(host.root().join("r"))
        .arg("--state-dir")
        .arg(host.root().join("s"))
        .arg("--worker")
        .arg(host.root().join("no-such-worker"))
        .arg("--secret-store")
        .arg("file")
        .env(
            kr_controller::testing::ACCOUNT_ORIGIN_VARIABLE,
            served.origin(),
        )
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(log.try_clone().expect("duplicates the log"))
        .spawn()
        .expect("the daemon starts");
    // The daemon says what it serves once its endpoints are bound, and that is the condition to
    // connect on. What it says after is kept in its log.
    let stdout = child.stdout.take().expect("the daemon's output");
    let _daemon = Daemon(Some(child));
    let (bound, ready) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        use std::io::{BufRead as _, Write as _};
        let mut log = log;
        let mut bound = Some(bound);
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            let _ = writeln!(log, "{line}");
            if line.starts_with("kr-controller: environment ")
                && let Some(bound) = bound.take()
            {
                let _ = bound.send(());
            }
        }
    });
    // The daemon's own words, for a failure that would otherwise say only that something is missing.
    let daemon_says = || std::fs::read_to_string(&log_path).unwrap_or_default();
    within("the daemon binds its endpoints", async {
        ready.await.unwrap_or_else(|_| {
            panic!(
                "the daemon ended before it said what it serves; its log says: {}",
                daemon_says()
            )
        });
    })
    .await;
    let endpoint = host
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .unwrap_or_else(|error| {
            panic!(
                "connects: {error}; the daemon's log says: {}",
                daemon_says()
            )
        });
    within(
        "the daemon's first question about backup storage",
        served.web().requests_reach(STATUS, 1),
    )
    .await;
    // The doctor asks the service itself, and gives it a few seconds to answer. A service that a
    // busy machine is slow to answer is a question the doctor says it could not settle, and what it
    // says the next time it asks is the service's answer to that one. So the check is asked for
    // until the doctor has heard the service within its patience; a refusal or anything else the
    // check says ends the test at once, and a service that never answers in time is the guard's.
    let check = within("the doctor to hear the storage service answer", async {
        loop {
            let result: HostDoctorResult = client
                .request(Method::HostDoctor, &())
                .await
                .expect("the call reaches the daemon")
                .expect("host.doctor is served on the local socket")
                .to_typed()
                .expect("a result of the declared shape");
            let check = result
                .checks
                .into_iter()
                .find(|check| check.id() == "managed-storage")
                .unwrap_or_else(|| {
                    panic!(
                        "the storage check is reported; the daemon's log says: {}",
                        std::fs::read_to_string(&log_path).unwrap_or_default()
                    )
                });
            if check.status == DoctorStatus::Ok
                || !check
                    .detail()
                    .contains("did not answer the last question in time")
            {
                return check;
            }
        }
    })
    .await;
    assert_eq!(check.status, DoctorStatus::Ok, "{}", check.detail());
    assert!(
        check.detail().contains("backup storage is on"),
        "{}",
        check.detail()
    );
    assert!(
        served
            .web()
            .arrived()
            .iter()
            .all(|request| request.token.as_deref().is_none_or(|token| token == TOKEN)),
        "only the token of the host's sign-in left the host"
    );
}

/// An account token, as a source hands it over.
#[derive(Debug)]
struct Bearer(String);

impl kr_client::services::account::AccountTokenSource for Bearer {
    fn token<'a>(
        &'a self,
        _scope: &'a str,
    ) -> kr_client::services::ServiceFuture<'a, AccountToken> {
        let token = AccountToken::new(self.0.clone());
        Box::pin(async move { token })
    }
}

/// The daemon publishes a generation to a Worker on this machine, and the owner finds it there.
///
/// This is the check that the stand-in is not what makes the others pass: the same daemon, with
/// the same writer key and the same transport, against the service the web repository serves. It
/// is ignored unless it is asked for, and then it needs the Worker to ask and the account tokens
/// that Worker's development sign-in wrote, so an ordinary run of this workspace sends nothing
/// anywhere:
///
/// ```text
/// node infra/scripts/testing/local-restore.mjs start   --state <dir> --name first --port <port>
/// node infra/scripts/testing/local-restore.mjs sign-in --state <dir> --name first --tokens <file>
/// KR_DEPLOYED_ORIGIN=http://127.0.0.1:<port> KR_BACKUP_TOKENS=<file> \
///   cargo test -p kr-controller --test managed_storage a_daemon_publishes_to_a_local_worker \
///   -- --ignored
/// ```
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "runs only against a Worker on this machine named by KR_DEPLOYED_ORIGIN and KR_BACKUP_TOKENS"]
async fn a_daemon_publishes_to_a_local_worker() {
    let (Some(origin), Some(tokens)) = (
        std::env::var("KR_DEPLOYED_ORIGIN").ok(),
        std::env::var_os("KR_BACKUP_TOKENS"),
    ) else {
        panic!("KR_DEPLOYED_ORIGIN and KR_BACKUP_TOKENS name the Worker to ask");
    };
    let tokens: serde_json::Value =
        serde_json::from_slice(&std::fs::read(tokens).expect("the tokens file")).expect("tokens");
    let secret = tokens[&origin]["write"]
        .as_str()
        .expect("a backup.write token for this origin")
        .to_owned();

    let host = kr_ipc::testing::TempHost::create();
    write_document(&host, Some(&origin));
    keep_sign_in(&host, &origin, &secret, &["openid", "backup.write"], 3600).await;
    let (controller, _endpoint, _serving) = start_daemon(&host, HeldTimer::automatic()).await;
    let writer = daemon_writer(&host);
    let archive = ArchiveId::new(kr_ipc::new_uuid());

    // The owner's device: its own key and the account's token. It turns backup storage on for the
    // account and enrols the daemon's writer, as it will for a host the owner trusts to back up.
    let owner = Arc::new(Owner {
        key: AuthorisationKeyPair::generate().expect("an owner key"),
    });
    let gateway = GatewayOrigin::new(origin.clone()).expect("the Worker's origin");
    let http: Arc<dyn ServiceHttp> = Arc::new(
        HttpService::with(
            gateway.clone(),
            kr_client::services::HttpDeadlines::default(),
            managed_response_limits(),
        )
        .expect("a transport"),
    );
    let storage = kr_client::services::ManagedStorageService::new(
        gateway.clone(),
        Arc::clone(&http),
        Arc::clone(&owner) as _,
    )
    .presenting(Arc::new(Bearer(secret.clone())));
    let status = kr_client::services::StorageService::status(&storage)
        .await
        .expect("the account's storage status");
    if status.backup != kr_client::services::BackupState::On {
        kr_client::services::StorageService::set_retention(
            &storage,
            &kr_client::services::RetentionChange {
                backup: kr_client::services::BackupState::On,
                daily_snapshots: None,
                expected_revision: status.retention_revision,
            },
        )
        .await
        .expect("backup storage is turned on");
    }
    let manifest = ManagedBackupManifestService::new(gateway, http, Arc::clone(&owner) as _);
    manifest
        .enrol(&enrolment(
            &owner.key,
            controller
                .backup_runtime()
                .expect("a carrier")
                .writer_public_key(),
            archive,
            1,
        ))
        .await
        .expect("the Worker enrols the writer");

    let sender = StoredEnvelopeKeyPair::generate().expect("a producer key");
    let device = StoredEnvelopeKeyPair::generate().expect("a device key");
    admit(
        &controller,
        &writer,
        (&sender, &device),
        archive,
        1,
        &[(1, plaintext(3 * 1024 * 1024)), (2, plaintext(2048))],
    );
    let runtime = controller.backup_runtime().expect("a carrier");
    let mut passes = runtime.passes();
    within("the generation is published at the Worker", async {
        loop {
            let published = controller
                .backup()
                .generation(archive, BackupGeneration::new(1))
                .expect("the store reads")
                .is_some_and(|record| {
                    record.production == Production::Complete && record.remote == Remote::Published
                });
            if published {
                break;
            }
            passes.changed().await.expect("the carrier is running");
        }
    })
    .await;

    let fetched = manifest
        .fetch(archive, None, None)
        .await
        .expect("the Worker answers the owner")
        .expect("the Worker holds the generation");
    assert_eq!(
        fetched.publication.payload.descriptor.backup_generation,
        BackupGeneration::new(1)
    );
    assert_eq!(fetched.publication.payload.writer_key_id, writer.key_id());
    eprintln!("a daemon published generation 1 of an archive at the Worker on {origin}");
}

/* -------------------------------------------------------------------------- */
/* A restore's reads, relayed                                                  */
/* -------------------------------------------------------------------------- */

/// Asks the daemon for one read of what the storage service holds, as `kr backup restore` does.
async fn relay_read(
    endpoint: &kr_ipc::paths::Endpoint,
    params: &BackupReadParams,
) -> Result<BackupReadResult, ProtocolError> {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    client
        .request(Method::BackupRead, params)
        .await
        .expect("the call reaches the daemon")
        .map(|value| value.to_typed().expect("a result of the declared shape"))
}

impl Rig {
    async fn read(&self, params: &BackupReadParams) -> Result<BackupReadResult, ProtocolError> {
        relay_read(&self.client_endpoint, params).await
    }

    /// One `backup.bundle.write` of `sealed` at the locator, from the place `expected` names.
    async fn write_bundle(
        &self,
        expected: kr_protocol::backup_bundle::BackupBundlePlace,
        sealed: Vec<u8>,
    ) -> Result<kr_protocol::backup_bundle::BackupBundleWriteResult, ProtocolError> {
        let params = kr_protocol::backup_bundle::BackupBundleWriteParams {
            locator: locator(),
            expected,
            request_id: Uuid::from_bytes(*kr_ipc::new_uuid().as_bytes()),
            signed_at_ms: kr_ipc::now_ms(),
            sealed_bundle: kr_protocol::scalars::Bytes::new(sealed),
        };
        let mut client = LocalClient::connect(&self.client_endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects");
        client
            .mutate(
                Method::BackupBundleWrite,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(self.host.environment_id()),
                &params,
            )
            .await
            .expect("the call reaches the daemon")
            .map(|value| value.to_typed().expect("a result of the declared shape"))
    }

    /// A read of `length` bytes of the first member object of the archive, from `offset`.
    fn object_read(offset: u64, length: u64) -> BackupReadParams {
        BackupReadParams::Object {
            archive_id: archive_id(),
            object_id: object_id(1),
            offset: kr_protocol::scalars::U64::new(offset),
            length: kr_protocol::scalars::U64::new(length),
        }
    }
}

fn locator() -> Uuid {
    Uuid::from_bytes([0x61; 16])
}

fn sealed_bundle_bytes() -> Vec<u8> {
    plaintext(2048)
}

/// KR-REQ-24.16, 20.19 and KR-ACC-033: a restore's reads reach the service through the daemon's
/// account, and the bundle read is signed by a key of its own that is neither the daemon's writer
/// nor anything the daemon stores. The daemon relays what the service held, and keeps apart a
/// bundle that is held, one that is not, a generation that is not there, and an error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restores_reads_reach_the_service_through_the_daemons_account_and_a_key_of_its_own() {
    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    rig.admit(1, &[(1, plaintext(1_300_000)), (2, plaintext(2048))]);
    rig.until("generation 1 is published", |rig| rig.published(1))
        .await;
    let web = Arc::clone(rig.served.web());

    // The service this host is configured for, and that a token is usable.
    match rig.read(&BackupReadParams::Service {}).await {
        Ok(BackupReadResult::Service { origin, sign_in }) => {
            assert_eq!(origin, rig.served.origin());
            assert_eq!(sign_in, BackupSignIn::Usable);
        }
        other => panic!("the service read: {other:?}"),
    }

    // A bundle the service holds, with its place in the order, and one it does not.
    let ciphertext = sealed_bundle_bytes();
    web.put_bundle(&locator().to_string(), ACCOUNT, ciphertext.clone());
    match rig
        .read(&BackupReadParams::Bundle { locator: locator() })
        .await
    {
        Ok(BackupReadResult::Bundle {
            bundle:
                BackupBundle::Held {
                    write_sequence,
                    revision,
                    recovery,
                    ciphertext: held,
                },
        }) => {
            assert_eq!(write_sequence.get(), 1);
            assert!(revision.0.is_some());
            assert!(recovery.0.is_none());
            assert_eq!(held.as_slice(), ciphertext.as_slice());
        }
        other => panic!("a held bundle: {other:?}"),
    }
    let nobody = Uuid::from_bytes([0x62; 16]);
    match rig
        .read(&BackupReadParams::Bundle { locator: nobody })
        .await
    {
        Ok(BackupReadResult::Bundle {
            bundle: BackupBundle::Absent { recovery },
        }) => assert!(recovery.0.is_none()),
        other => panic!("an absent bundle: {other:?}"),
    }
    // A collection put back from an export names its history, held or not.
    let history = Uuid::from_bytes([0x63; 16]);
    web.put_bundle_back(&nobody.to_string(), &history.to_string());
    match rig
        .read(&BackupReadParams::Bundle { locator: nobody })
        .await
    {
        Ok(BackupReadResult::Bundle {
            bundle: BackupBundle::Absent { recovery },
        }) => assert_eq!(recovery.0, Some(history)),
        other => panic!("an absent bundle in a put-back history: {other:?}"),
    }
    // A locator another account owns is told as an absent one is.
    web.put_bundle(
        &Uuid::from_bytes([0x64; 16]).to_string(),
        "account-two",
        ciphertext,
    );
    assert!(matches!(
        rig.read(&BackupReadParams::Bundle {
            locator: Uuid::from_bytes([0x64; 16])
        })
        .await,
        Ok(BackupReadResult::Bundle {
            bundle: BackupBundle::Absent { .. }
        })
    ));

    // The bundle read was signed as an installation, by a key that is not the daemon's writer, and
    // carried the host's token; the control is that the writer's own requests are signed as a host.
    let writer = rig
        .controller
        .backup_runtime()
        .expect("a carrier")
        .writer_public_key();
    let host_authorisation = {
        let store = open_store_in(&rig.host.environment().secrets_dir()).expect("the secret store");
        *kr_crypto::store::load_device_keys(
            store.store.as_ref(),
            &kr_controller::service::net::device_key_scope(rig.host.environment_id()),
        )
        .expect("the store reads")
        .expect("the daemon made its device keys")
        .authorisation
        .public()
    };
    let arrived = web.arrived();
    let bundle_reads: Vec<_> = arrived.iter().filter(|got| got.path == SYNC).collect();
    assert_eq!(bundle_reads.len(), 4);
    let keys: Vec<_> = bundle_reads
        .iter()
        .map(|got| got.signed_by.expect("signed"))
        .collect();
    assert!(keys.iter().all(|(signer, key)| {
        *signer == ServiceRequestSigner::Installation
            && *key != writer
            && *key != host_authorisation
    }));
    assert!(
        keys.windows(2).all(|pair| pair[0].1 == pair[1].1),
        "one key for the process, made in memory"
    );
    assert!(
        bundle_reads
            .iter()
            .all(|got| got.token.as_deref() == Some(TOKEN))
    );
    assert!(
        arrived
            .iter()
            .filter(|got| got.path == "/api/storage/upload/create")
            .all(|got| got.signed_by.expect("signed").0 == ServiceRequestSigner::Host),
        "the carrier signs as a host, which the sync route refuses"
    );

    // The newest generation, and none as new as a checkpoint the service has not reached.
    match rig
        .read(&BackupReadParams::Generation {
            archive_id: archive_id(),
            checkpoint: Nullable::null(),
        })
        .await
    {
        Ok(BackupReadResult::Generation { publication }) => {
            let publication = publication.0.expect("the generation the carrier published");
            assert_eq!(
                publication.payload.descriptor.backup_generation,
                BackupGeneration::new(1)
            );
            assert_eq!(publication.payload.writer_key_id, rig.writer.key_id());
        }
        other => panic!("the generation read: {other:?}"),
    }
    let ahead = ArchiveCheckpoint {
        archive_id: archive_id(),
        backup_generation: BackupGeneration::new(9),
        encrypted_manifest_hash: kr_protocol::scalars::Digest256::from_bytes([7; 32]),
        verified_at_ms: TimestampMs::new(1),
    };
    match rig
        .read(&BackupReadParams::Generation {
            archive_id: archive_id(),
            checkpoint: Nullable::some(ahead),
        })
        .await
    {
        Ok(BackupReadResult::Generation { publication }) => assert!(
            publication.0.is_none(),
            "nothing as new as the checkpoint is an answer, not an error"
        ),
        other => panic!("a generation held to a checkpoint ahead of it: {other:?}"),
    }

    // The ciphertext of an object, in ranges that join to what the service stores; a range past
    // the bound, or an empty one, is refused before anything is sent.
    let stored = web
        .stored(&archive_id().to_string(), &object_id(1).to_string())
        .expect("the object the carrier uploaded");
    let mut joined = Vec::new();
    while joined.len() < stored.len() {
        let want = u64::try_from(stored.len() - joined.len())
            .expect("a length")
            .min(512 * 1024);
        match rig.read(&Rig::object_read(joined.len() as u64, want)).await {
            Ok(BackupReadResult::Object { bytes }) => joined.extend_from_slice(bytes.as_slice()),
            other => panic!("an object read: {other:?}"),
        }
    }
    assert_eq!(joined, stored);
    for length in [0, 512 * 1024 + 1] {
        let refused = rig
            .read(&Rig::object_read(0, length))
            .await
            .expect_err("an unreasonable range is refused");
        assert_eq!(refused.code, ErrorCode::InvalidArgument);
    }
}

/// What a restore is told of the sign-in is what the doctor tells a person: a host that cannot
/// present a token says why, and a read of the bundle, which needs one, sends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_cannot_present_a_token_says_why_and_sends_no_bundle_read() {
    for (token, expected) in [
        (Token::None, BackupSignIn::SignedOut),
        (Token::WithoutTheScope, BackupSignIn::WithoutScope),
        (Token::NotRenewable, BackupSignIn::NotRenewed),
    ] {
        let rig = Rig::start(
            Arrangement {
                token,
                ..Arrangement::NORMAL
            },
            HeldTimer::automatic(),
        )
        .await;
        match rig.read(&BackupReadParams::Service {}).await {
            Ok(BackupReadResult::Service { sign_in, .. }) => assert_eq!(sign_in, expected),
            other => panic!("{token:?}: {other:?}"),
        }
        let refused = rig
            .read(&BackupReadParams::Bundle { locator: locator() })
            .await
            .expect_err("no token, no bundle read");
        assert_ne!(refused.code, ErrorCode::InvalidArgument);
        // The failure is this host's, and the words say so rather than blaming the service.
        assert!(
            !refused.message.contains("storage service"),
            "{token:?}: {}",
            refused.message
        );
        assert_eq!(
            rig.served.web().requests_to(SYNC),
            0,
            "{token:?}: nothing about a bundle left the host"
        );
    }
}

/// The host is configured for no storage service: a read says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_selects_no_storage_service_has_nothing_to_read() {
    let rig = Rig::start(
        Arrangement {
            selects_the_service: false,
            enrolled: false,
            ..Arrangement::NORMAL
        },
        HeldTimer::automatic(),
    )
    .await;
    let refused = rig
        .read(&BackupReadParams::Service {})
        .await
        .expect_err("no service to read");
    assert_eq!(refused.code, ErrorCode::HostNotConfigured);
}

/// KR-REQ-24.27: while privacy mode is on the daemon reads nothing for a restore, and an answer
/// whose read ended under another state than it began under is not given.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restores_reads_are_refused_while_privacy_mode_is_on_and_held_to_the_state_they_were_read_under()
 {
    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    rig.admit(1, &[(1, plaintext(2048))]);
    rig.until("generation 1 is published", |rig| rig.published(1))
        .await;
    let web = Arc::clone(rig.served.web());
    web.put_bundle(&locator().to_string(), ACCOUNT, sealed_bundle_bytes());
    let reads = || {
        [
            BackupReadParams::Bundle { locator: locator() },
            BackupReadParams::Generation {
                archive_id: archive_id(),
                checkpoint: Nullable::null(),
            },
            Rig::object_read(0, 1024),
        ]
    };

    // The control: with privacy mode off every read answers.
    for read in reads() {
        assert!(rig.read(&read).await.is_ok(), "{read:?}");
    }

    // On: all three are refused, nothing is sent for them, and the service question still answers.
    assert!(rig.set_privacy(true).await);
    rig.until("the fence ended the work in hand", Rig::every_attempt_ended)
        .await;
    let sent = web.arrived().len();
    for read in reads() {
        let refused = rig.read(&read).await.expect_err("refused while private");
        assert_eq!(refused.code, ErrorCode::PermissionDenied, "{read:?}");
    }
    assert_eq!(
        web.arrived().len(),
        sent,
        "nothing was sent for a refused read"
    );
    assert!(matches!(
        rig.read(&BackupReadParams::Service {}).await,
        Ok(BackupReadResult::Service { .. })
    ));

    // Off again, and a read in flight when it turns on is not given: the service answers after
    // privacy mode was enabled, and the daemon holds the answer back.
    assert!(rig.set_privacy(false).await);
    let reads_before = web.requests_to(OBJECT_READ);
    web.fail(OBJECT_READ, 1, Moment::Slow);
    let endpoint = rig.client_endpoint.clone();
    let in_flight =
        tokio::spawn(async move { relay_read(&endpoint, &Rig::object_read(0, 1024)).await });
    within(
        "the read reaches the service",
        web.requests_reach(OBJECT_READ, reads_before + 1),
    )
    .await;
    assert!(rig.set_privacy(true).await);
    web.release_held();
    let held = within("the held read ends", in_flight)
        .await
        .expect("the read task");
    assert_eq!(
        held.expect_err("an answer read before privacy mode was enabled is not given")
            .code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        web.requests_to(OBJECT_READ),
        reads_before + 1,
        "the read did reach the service: it was the answer that was held back, not the request"
    );
}

/// KR-REQ-24.16: the recovery bundle is key material, not content, so the daemon relays the write
/// that records a checkpoint in it whether privacy mode is on or off. The restore that makes the
/// call refuses to run under privacy mode before it does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_recovery_bundle_is_written_while_privacy_mode_is_on() {
    use kr_protocol::backup_bundle::{BackupBundlePlace, BackupBundleWriteResult};

    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    let web = Arc::clone(rig.served.web());
    let at = locator().to_string();
    web.put_bundle(&at, ACCOUNT, sealed_bundle_bytes());
    let BackupReadResult::Bundle {
        bundle:
            BackupBundle::Held {
                write_sequence,
                revision,
                recovery,
                ..
            },
    } = rig
        .read(&BackupReadParams::Bundle { locator: locator() })
        .await
        .expect("the bundle is read")
    else {
        panic!("the service holds the bundle");
    };
    let read_at = BackupBundlePlace {
        write_sequence,
        revision,
        recovery,
    };

    // The control: with privacy mode off the write is relayed.
    let first = plaintext(4096);
    let BackupBundleWriteResult::Written { place } = rig
        .write_bundle(read_at, first.clone())
        .await
        .expect("relayed with privacy mode off")
    else {
        panic!("the bundle moved on");
    };
    assert_eq!(web.bundle(&at), Some(first));

    // On: the next write is relayed as well.
    assert!(rig.set_privacy(true).await);
    let second = plaintext(8192);
    let written = rig
        .write_bundle(place, second.clone())
        .await
        .expect("privacy mode does not stop the write of key material");
    assert!(matches!(written, BackupBundleWriteResult::Written { .. }));
    assert_eq!(web.bundle(&at), Some(second));
}

/// A write of the recovery bundle moves a bundle that is there on. A place with no name is where
/// nothing was written, and the service reads a write against it as the first one, so the daemon
/// sends nothing for it and the bundle is not made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_of_the_recovery_bundle_against_a_place_with_no_name_makes_no_bundle() {
    use kr_protocol::backup_bundle::BackupBundlePlace;

    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    let web = Arc::clone(rig.served.web());
    let at = locator().to_string();
    let sent = web.arrived().len();
    let refused = rig
        .write_bundle(
            BackupBundlePlace {
                write_sequence: kr_protocol::scalars::U64::new(1),
                revision: Nullable::null(),
                recovery: Nullable::null(),
            },
            plaintext(4096),
        )
        .await
        .expect_err("a write against a place with no name is refused");
    assert_eq!(refused.code, ErrorCode::InvalidArgument);
    assert_eq!(web.bundle(&at), None, "no bundle was made");
    assert_eq!(web.arrived().len(), sent, "nothing was sent for it");
}

/// A delay the service names to a restore's read is owed to everything that asks next: the relay
/// sends nothing inside it and answers what is left, and an hour is the most it is held to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delay_the_service_names_to_a_restores_read_is_owed_to_every_later_read() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    rig.admit(1, &[(1, plaintext(4096))]);
    // The timer holds every wait of the carrier for the whole case. A wait that ended by itself
    // would end the delay the relay met as well, whenever the carrier looked inside it (the tail of
    // the iteration that published may): the carrier waits out a delay it finds owed, and counts it
    // as passed when its wait ends.
    rig.until("generation 1 is published", |rig| rig.published(1))
        .await;

    let busy = |seconds| Moment::Refuse {
        status: 429,
        code: "RATE_LIMITED",
        retry_after_seconds: Some(seconds),
    };
    web.fail(OBJECT_READ, 1, busy(30));
    let wait_of = |answer: Result<BackupReadResult, ProtocolError>| match answer {
        Ok(BackupReadResult::Wait {
            retry_after_seconds,
        }) => retry_after_seconds.get(),
        other => panic!("a wait: {other:?}"),
    };
    assert_eq!(wait_of(rig.read(&Rig::object_read(0, 1024)).await), 30);
    let sent = web.requests_to(OBJECT_READ);

    // Inside the delay no read of any kind leaves the host, and each answers what is left.
    timer.advance(Duration::from_secs(10));
    assert_eq!(wait_of(rig.read(&Rig::object_read(0, 1024)).await), 20);
    assert_eq!(
        wait_of(
            rig.read(&BackupReadParams::Bundle { locator: locator() })
                .await
        ),
        20
    );
    assert_eq!(web.requests_to(OBJECT_READ), sent);
    assert_eq!(web.requests_to(SYNC), 0);
    assert!(matches!(
        rig.read(&BackupReadParams::Service {}).await,
        Ok(BackupReadResult::Service { .. })
    ));

    // Past it, a read goes through (the control).
    timer.advance(Duration::from_secs(21));
    assert!(matches!(
        rig.read(&Rig::object_read(0, 1024)).await,
        Ok(BackupReadResult::Object { .. })
    ));

    // A delay longer than an hour is held to an hour.
    web.fail(OBJECT_READ, 1, busy(7200));
    assert_eq!(wait_of(rig.read(&Rig::object_read(0, 1024)).await), 3600);
    timer.advance(Duration::from_secs(3601));
    assert!(rig.read(&Rig::object_read(0, 1024)).await.is_ok());
}

/// A service's refusal can repeat what it was asked, the locator among it, so the daemon answers a
/// refusal with its code and a sentence of its own, and the locator is nowhere in the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_the_service_words_with_the_locator_reaches_the_restore_without_it() {
    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    let web = Arc::clone(rig.served.web());
    web.put_bundle(&locator().to_string(), ACCOUNT, sealed_bundle_bytes());
    web.fail(
        SYNC,
        1,
        Moment::Echo {
            status: 500,
            code: "INTERNAL",
        },
    );
    let refused = rig
        .read(&BackupReadParams::Bundle { locator: locator() })
        .await
        .expect_err("the service refused");
    assert!(
        !refused.message.contains(&locator().to_string()),
        "the locator is not in what the daemon says"
    );
    assert!(!refused.message.contains("locator"), "{}", refused.message);
    // The control: the request the service refused did carry the locator.
    let arrived = web.arrived();
    let sent = arrived
        .iter()
        .find(|got| got.path == SYNC)
        .expect("a bundle read");
    assert!(sent.body.to_string().contains(&locator().to_string()));
}

/// The delay is one record for the whole host. A delay a restore's read meets holds the carrier of
/// the host's own backups, and a delay the carrier met holds a restore's read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_relay_and_the_carrier_owe_the_service_one_delay_between_them() {
    let busy = Moment::Refuse {
        status: 429,
        code: "RATE_LIMITED",
        retry_after_seconds: Some(600),
    };

    // A restore's read meets the delay; work that reaches the carrier afterwards waits it out and
    // sends nothing in the meantime.
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    web.put_bundle(&locator().to_string(), ACCOUNT, sealed_bundle_bytes());
    web.fail(SYNC, 1, busy);
    assert!(matches!(
        rig.read(&BackupReadParams::Bundle { locator: locator() })
            .await,
        Ok(BackupReadResult::Wait { .. })
    ));
    let sent = web.arrived().len();
    rig.admit(1, &[(1, plaintext(2048))]);
    rig.controller.backup_runtime().expect("a carrier").wake();
    let (waited, _) = within("the carrier waits out the delay", timer.next_wait()).await;
    assert_eq!(waited, Duration::from_secs(600));
    assert_eq!(
        web.arrived().len(),
        sent,
        "the carrier sent nothing inside a delay a restore's read met"
    );
    rig.fence().await;
    drop(rig);

    // The carrier meets the delay at its first question; a restore's read then sends nothing.
    let timer = HeldTimer::held();
    let rig = Rig::start(
        Arrangement {
            first_status: Some(busy),
            ..Arrangement::NORMAL
        },
        Arc::clone(&timer),
    )
    .await;
    let web = Arc::clone(rig.served.web());
    let (waited, _) = within("the carrier waits out the delay", timer.next_wait()).await;
    assert!(waited >= Duration::from_secs(600), "{waited:?}");
    web.put_bundle(&locator().to_string(), ACCOUNT, sealed_bundle_bytes());
    match rig
        .read(&BackupReadParams::Bundle { locator: locator() })
        .await
    {
        Ok(BackupReadResult::Wait {
            retry_after_seconds,
        }) => assert_eq!(retry_after_seconds.get(), 600),
        other => panic!("a read inside a delay the carrier met: {other:?}"),
    }
    assert_eq!(web.requests_to(SYNC), 0);
}

/// A short delay on the bundle route comes back to the caller at once, and nothing in the daemon
/// waits it out and sends the request again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_short_delay_on_a_bundle_read_is_the_callers_to_wait_out() {
    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    let web = Arc::clone(rig.served.web());
    web.put_bundle(&locator().to_string(), ACCOUNT, sealed_bundle_bytes());
    web.fail(
        SYNC,
        1,
        Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(2),
        },
    );
    match rig
        .read(&BackupReadParams::Bundle { locator: locator() })
        .await
    {
        Ok(BackupReadResult::Wait {
            retry_after_seconds,
        }) => assert_eq!(retry_after_seconds.get(), 2),
        other => panic!("a short delay is a wait: {other:?}"),
    }
    assert_eq!(web.requests_to(SYNC), 1, "the request was not sent again");
}

/// A sealed bundle is at most 128 KiB, so a service that answers with more is not behaving, and
/// the daemon says so in its own words rather than passing the bytes on or calling it the
/// service's refusal. The control is a bundle of exactly the most.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bundle_larger_than_any_sealed_bundle_is_refused_by_name_and_one_at_the_limit_is_not() {
    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    let web = Arc::clone(rig.served.web());
    let most = kr_protocol::backup_read::BACKUP_READ_MAX_BUNDLE_BYTES;
    web.put_bundle(&locator().to_string(), ACCOUNT, plaintext(most));
    match rig
        .read(&BackupReadParams::Bundle { locator: locator() })
        .await
    {
        Ok(BackupReadResult::Bundle {
            bundle: BackupBundle::Held { ciphertext, .. },
        }) => assert_eq!(ciphertext.len(), most),
        other => panic!("a bundle at the limit: {other:?}"),
    }
    let over = Uuid::from_bytes([0x65; 16]);
    web.put_bundle(&over.to_string(), ACCOUNT, plaintext(most + 1));
    let refused = rig
        .read(&BackupReadParams::Bundle { locator: over })
        .await
        .expect_err("a bundle over the limit");
    assert_eq!(refused.code, ErrorCode::ResourceUnavailable);
    assert!(
        refused.message.contains(&most.to_string()),
        "the limit is named: {}",
        refused.message
    );
    assert!(!refused.message.contains(&over.to_string()));
}

/// An object the account owns reads; one another account owns is told as no object is, and neither
/// is a refusal in the service's words.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_object_another_account_stored_is_told_as_no_object_is() {
    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::automatic()).await;
    let web = Arc::clone(rig.served.web());
    let (mine, theirs) = (object_id(0x41), object_id(0x42));
    let archive = archive_id().to_string();
    web.put_object(&archive, &mine.to_string(), ACCOUNT, plaintext(4096));
    web.put_object(
        &archive,
        &theirs.to_string(),
        "account-two",
        plaintext(4096),
    );
    let read = |object: BackupObjectId| BackupReadParams::Object {
        archive_id: archive_id(),
        object_id: object,
        offset: kr_protocol::scalars::U64::new(0),
        length: kr_protocol::scalars::U64::new(1024),
    };
    assert!(matches!(
        rig.read(&read(mine)).await,
        Ok(BackupReadResult::Object { .. })
    ));
    let theirs = rig
        .read(&read(theirs))
        .await
        .expect_err("not this account's");
    let nothing = rig
        .read(&read(object_id(0x43)))
        .await
        .expect_err("no such object");
    assert_eq!(theirs.code, nothing.code);
    assert_eq!(theirs.message, nothing.message);
}

/// Every request of the backup clients is held to the account the backups belong to, where the
/// token is handed out: a host signed in as another account than the setup's sends nothing, says so
/// at `kr doctor`, and goes on when the account is the one the backups belong to again. The control
/// is the same host before it signed in as another account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_signed_in_as_another_account_than_its_backups_belong_to_sends_nothing() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    // The setup is the first account's, and the host is signed in as another before it commits, so
    // the producer, which this host's document wakes, has nothing it may send either.
    let mark = rig
        .controller
        .host_account()
        .mark_at(&rig.origin())
        .expect("an account is signed in");
    rig.sign_in_as("account-2").await;
    rig.set_up_for(mark);
    rig.admit_to_an_enrolled_archive(1, &[(1, plaintext(2048))]);
    within("the carrier says the account is another", async {
        loop {
            let (_, detail) = rig.storage_check().await;
            if detail.contains("another account") {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(web.requests_to(CREATE), 0, "no upload was begun");
    assert_eq!(web.requests_to(PART), 0);
    assert!(
        rig.storage_remedy()
            .await
            .contains("kr backup setup --replace")
    );

    // The control: the account the backups belong to, and the host goes on. The doctor looks
    // again at the token, which wakes a carrier that found work and no usable token.
    rig.sign_in_as("account-1").await;
    rig.storage_check().await;
    timer.run_by_itself();
    rig.until("the generation is published", |rig| rig.published(1))
        .await;
}

/// A request that passed its checks under one account and asks for its token after a replacement of
/// the setup committed is refused before it is signed, however its checks said: the carrier notes
/// the binding's epoch at the top of an iteration and the token source holds each request in it to
/// that epoch. A request outside an iteration is held to the account only, and the control is the
/// same request before the replacement.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_in_flight_when_a_replacement_commits_is_refused_its_token() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.set_up();
    let backup = rig.controller.backup();
    let source = rig
        .controller
        .host_account()
        .bound_tokens_for(&rig.origin(), backup.binding());
    let scope = "backup.write";

    // The control, inside an iteration that began before any replacement.
    let epoch = backup.binding().read().epoch;
    kr_controller::backup::binding::in_iteration(epoch, source.token(scope))
        .await
        .expect("a token before the replacement");

    // The replacement of the same account commits while a request waits for its token.
    let other = ArchiveId::new(Uuid::from_bytes([0x12; 16]));
    let mut replacement = backup.setup().expect("a read").expect("a setup").record;
    replacement.archive_id = other;
    replacement.kit_fingerprint = "QQQQ2345".to_owned();
    backup
        .commit_setup(&replacement, true, TimestampMs::new(2_000), &|write| {
            write()
        })
        .expect("the replacement commits");
    let refused = kr_controller::backup::binding::in_iteration(epoch, source.token(scope)).await;
    assert!(refused.is_err(), "the request began before the commit");
    assert!(
        !refused
            .as_ref()
            .err()
            .is_some_and(|error| error.code() == ErrorCode::UnknownSession),
        "not the code the uploader reads as the service's answer of not found"
    );
    // Outside an iteration, and in one that began after the commit, the same account has its token.
    source.token(scope).await.expect("outside an iteration");
    let later = backup.binding().read().epoch;
    kr_controller::backup::binding::in_iteration(later, source.token(scope))
        .await
        .expect("an iteration that began after the commit");
}

/// The ciphertext of a generation whose production is over leaves the disk at the top of the
/// carrier's iteration, whatever the service or the account is doing: the host is signed out and
/// still gives its disk back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signed_out_host_still_gives_back_the_ciphertext_of_a_finished_generation() {
    let timer = HeldTimer::held();
    let rig = Rig::start(
        Arrangement {
            token: Token::None,
            ..Arrangement::NORMAL
        },
        Arc::clone(&timer),
    )
    .await;
    let runtime = rig.controller.backup_runtime().expect("a carrier");
    let mut passes = runtime.passes();
    within("the pass the carrier began with", async {
        while *passes.borrow_and_update() < 1 {
            passes.changed().await.expect("the carrier is running");
        }
    })
    .await;
    rig.admit(1, &[(1, plaintext(2048))]);
    let backup = rig.controller.backup();
    let staged = backup.staging_root();
    assert!(walk(&staged) > 0, "the ciphertext is staged");

    backup
        .cancel_production(
            archive_id(),
            BackupGeneration::new(1),
            "given up in this test",
            TimestampMs::new(2_000),
        )
        .expect("production ends");
    rig.until("the ciphertext is released", |_| walk(&staged) == 0)
        .await;
    assert!(
        backup
            .objects(archive_id(), BackupGeneration::new(1))
            .expect("a read")
            .iter()
            .all(|object| object.local_state == kr_controller::backup::store::LocalState::Absent)
    );
}

fn walk(root: &std::path::Path) -> usize {
    let mut files = 0;
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
        {
            if entry.path().is_dir() {
                directories.push(entry.path());
            } else {
                files += 1;
            }
        }
    }
    files
}

// ---------------------------------------------------------------------------------------------
// The host makes its backups.
// ---------------------------------------------------------------------------------------------

/// A closed session the registry holds a closure for, with output in its spool, written into the
/// host tree before the daemon starts.
fn closed_session(
    host: &kr_ipc::testing::TempHost,
    output: &[u8],
    closed_at_ms: u64,
) -> kr_protocol::ids::SessionId {
    use kr_controller::registry::{LaunchPhase, Registry};
    use kr_protocol::ids::{ActorId, SessionEpoch, SessionId};
    use kr_protocol::session::{ClosureReason, ClosureRecord, Durability, OwnershipCoverage};

    let mut registry = Registry::open(
        host.environment().registry_database(),
        host.environment_id(),
    )
    .expect("the registry");
    let admission = registry
        .reserve(
            &ActorId::new("local:501").expect("a principal"),
            kr_ipc::new_uuid(),
            kr_protocol::scalars::Digest256::from_bytes([1; 32]),
            &[0xa0],
            TimestampMs::new(1),
        )
        .expect("a reservation");
    let session_id: SessionId = admission.reservation.session_id;
    registry
        .set_phase(admission.reservation.reservation_id, LaunchPhase::Closed)
        .expect("the session closes");
    registry
        .record_closure(&ClosureRecord {
            session_id,
            session_epoch: SessionEpoch::V1,
            reason: ClosureReason::RootExit,
            root_exit_code: Nullable::some(kr_protocol::scalars::U64::new(0)),
            root_signal: Nullable::null(),
            terminated: Vec::new(),
            surviving: Vec::new(),
            ownership_coverage: OwnershipCoverage::Complete,
            durability: Durability::Durable,
            closed_at_ms: TimestampMs::new(closed_at_ms),
        })
        .expect("the closure");
    let mut history = kr_worker::history::OutputHistory::with_spool(
        8,
        host.environment().session_spool(session_id),
        kr_worker::history::SpoolLayout::new(8, 1 << 20),
    )
    .expect("a spool");
    history.append(output).expect("append output");
    session_id
}

/// What a generation holds, opened as the recovery recipient opens it: the members by name, with
/// their plaintext.
fn opened_members(rig: &Rig, generation: u64) -> std::collections::BTreeMap<String, Vec<u8>> {
    opened_members_as(
        rig,
        generation,
        &kr_crypto::backup::ArchiveReader::Device(&rig.device),
    )
}

/// What a generation holds, opened as `reader` opens it, with every member by name. A generation
/// whose members share a name is a fault of the host's, so the name stands for one member.
fn opened_members_as(
    rig: &Rig,
    generation: u64,
    reader: &kr_crypto::backup::ArchiveReader<'_>,
) -> std::collections::BTreeMap<String, Vec<u8>> {
    let mut named = std::collections::BTreeMap::new();
    for (name, plaintext) in opened_generation_as(rig, generation, reader).members {
        assert!(
            named.insert(name.clone(), plaintext).is_none(),
            "two members of the generation are named {name}"
        );
    }
    named
}

/// A generation opened as a reader opens it, object by object.
struct OpenedGeneration {
    /// The descriptor, as the host recorded it when it sealed the generation: it is not encrypted.
    descriptor: Vec<u8>,
    /// The whole manifest object, decrypted and verified: the signed manifest and every member key
    /// wrap, which `open_archive` keeps to itself.
    payload: kr_protocol::archive::ManifestPayload,
    /// Every member in the order the manifest names them, with its plaintext. Two members may share
    /// a name here: nothing is collected by name.
    members: Vec<(String, Vec<u8>)>,
}

/// What a generation is made of, opened as `reader` opens it.
fn opened_generation_as(
    rig: &Rig,
    generation: u64,
    reader: &kr_crypto::backup::ArchiveReader<'_>,
) -> OpenedGeneration {
    use kr_crypto::backup::{ArchiveExpectation, GenerationExpectation, open_archive};

    let record = rig
        .controller
        .backup()
        .generation(archive_id(), BackupGeneration::new(generation))
        .expect("a read")
        .expect("the generation");
    let descriptor_bytes = record.descriptor.expect("a descriptor");
    let descriptor =
        kr_protocol::archive::ArchiveDescriptor::from_canonical_bytes(&descriptor_bytes)
            .expect("a descriptor");
    let web = rig.served.web();
    let stored = |object: BackupObjectId| {
        web.stored(&archive_id().to_string(), &object.to_string())
            .expect("the service holds the object")
    };
    let manifest = stored(descriptor.encrypted_manifest.object_id);
    let sender = daemon_producer(&rig.host);
    let opened = open_archive(
        reader,
        sender.public(),
        &[TrustedWriter {
            writer_key_id: rig.writer.key_id(),
            signing_key: *rig.writer.public(),
            enrolled_at_ms: TimestampMs::new(1_000),
        }],
        &ArchiveExpectation {
            archive_id: archive_id(),
            generation: GenerationExpectation::Unverified,
        },
        &descriptor_bytes,
        &manifest,
    )
    .expect("the recovery recipient opens the generation");
    let payload = manifest_payload_as(reader, sender.public(), &descriptor, &manifest);
    assert_eq!(
        &payload.manifest,
        opened.manifest(),
        "the payload read here is the manifest the archive opened"
    );
    let members = opened
        .objects()
        .iter()
        .map(|entry| {
            let restored = opened
                .restore_object(
                    reader,
                    sender.public(),
                    entry.object.object_id,
                    &stored(entry.object.object_id),
                )
                .expect("a member opens");
            (entry.filename.clone(), restored.plaintext.expose().to_vec())
        })
        .collect();
    OpenedGeneration {
        payload,
        descriptor: descriptor_bytes,
        members,
    }
}

/// The manifest object of a generation as `reader` decrypts it, whole: `open_archive` hands out the
/// signed manifest and keeps the member key wraps, so a scan of everything the object holds opens
/// it here, under the context `open_archive` checks the manifest key's wrap against.
fn manifest_payload_as(
    reader: &kr_crypto::backup::ArchiveReader<'_>,
    sender: &kr_protocol::scalars::StoredEnvelopeKey,
    descriptor: &kr_protocol::archive::ArchiveDescriptor,
    encrypted_manifest: &[u8],
) -> kr_protocol::archive::ManifestPayload {
    use kr_crypto::backup::ArchiveReader;
    use kr_protocol::archive::{
        KeyWrapContext, KeyWrapFormat, KeyWrapPurpose, MANIFEST_PAYLOAD_LIMITS,
    };

    let reader_key_id = reader.key_id();
    let wrap = kr_crypto::archive::manifest_wrap_for(descriptor, &reader_key_id)
        .expect("a manifest key wrap addressed to the reader");
    let expected = KeyWrapContext {
        format: KeyWrapFormat::V1,
        purpose: KeyWrapPurpose::ManifestKey,
        archive_id: descriptor.archive_id,
        backup_generation: descriptor.backup_generation,
        object_id: descriptor.encrypted_manifest.object_id,
        encrypted_object_hash: descriptor.encrypted_manifest.encrypted_object_hash,
        sender_key_id: kr_crypto::backup::recipient_key_id(sender),
        recipient_key_id: reader_key_id,
    };
    let key = match reader {
        ArchiveReader::Device(keys) => {
            kr_crypto::archive::unwrap_object_key(keys, sender, wrap, &expected)
        }
        ArchiveReader::Recovery(recovery) => {
            kr_crypto::archive::unwrap_object_key_with_recovery(recovery, sender, wrap, &expected)
        }
    }
    .expect("the manifest key opens");
    let plaintext = kr_crypto::archive::decrypt_object(
        &key,
        &descriptor.encrypted_manifest,
        encrypted_manifest,
    )
    .expect("the manifest object decrypts");
    kr_cbor::from_canonical_slice(plaintext.expose(), &MANIFEST_PAYLOAD_LIMITS)
        .expect("a manifest payload")
}

/// The keys the wraps of a generation seal for `reader`, as the reader unwraps them: the manifest's
/// key and each member's. A scan reads them, so that a wrap that holds a key the host keeps in place
/// of the member's own is read, and not only its ciphertext.
fn keys_sealed_for(
    reader: &kr_crypto::backup::ArchiveReader<'_>,
    sender: &kr_protocol::scalars::StoredEnvelopeKey,
    descriptor: &kr_protocol::archive::ArchiveDescriptor,
    payload: &kr_protocol::archive::ManifestPayload,
) -> Vec<(String, Vec<u8>)> {
    use kr_crypto::backup::ArchiveReader;

    let reader_id = reader.key_id();
    let unwrap = |wrap: &kr_protocol::archive::SealedKeyWrap| -> Vec<u8> {
        match reader {
            ArchiveReader::Device(keys) => {
                kr_crypto::archive::unwrap_object_key(keys, sender, wrap, &wrap.context)
            }
            ArchiveReader::Recovery(recovery) => {
                kr_crypto::archive::unwrap_object_key_with_recovery(
                    recovery,
                    sender,
                    wrap,
                    &wrap.context,
                )
            }
        }
        .expect("a wrap addressed to the reader opens")
        .expose()
        .to_vec()
    };
    let mut keys = Vec::new();
    for wrap in &descriptor.manifest_key_wraps {
        if wrap.context.recipient_key_id == reader_id {
            keys.push(("the manifest's key".to_owned(), unwrap(wrap)));
        }
    }
    for wrap in &payload.member_key_wraps {
        if wrap.context.recipient_key_id == reader_id {
            keys.push((
                format!("the key of member object {}", wrap.context.object_id),
                unwrap(wrap),
            ));
        }
    }
    keys
}

/// A generation is made of a closed session and the configuration document, uploaded, published,
/// and opened by the recovery recipient with the members the convention names. A second pass finds
/// nothing changed and makes no second generation; a changed document, a day later, makes the next
/// one, numbered after the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_host_makes_a_backup_of_a_closed_session_and_its_configuration_once_a_day() {
    let timer = HeldTimer::held();
    let mut closed = None;
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        closed = Some(closed_session(
            host,
            b"first line\r\nsecond line\r\n",
            9_000,
        ));
    })
    .await;
    let session = closed.expect("a closed session");
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.set_up();
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;

    let members = opened_members(&rig, 1);
    let names: Vec<&str> = members.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "host/configuration.json".to_owned(),
            format!("sessions/{session}.json")
        ]
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
    );
    let document: serde_json::Value =
        serde_json::from_slice(&members[&format!("sessions/{session}.json")])
            .expect("a session export");
    assert_eq!(document["format"], "kalareach-session-export/2");
    let output: Vec<u8> = document["output"]["chunks"]
        .as_array()
        .expect("chunks")
        .iter()
        .flat_map(|chunk| {
            kr_protocol::scalars::from_base64url(chunk["base64url"].as_str().expect("text"))
                .expect("decodes")
        })
        .collect();
    assert_eq!(output, b"first line\r\nsecond line\r\n");

    // Nothing changed: a day later there is still one generation.
    timer.advance_day(Duration::from_secs(25 * 3600));
    rig.controller.backup().signals().produce.notify_one();
    within("the producer sees nothing changed", async {
        loop {
            let (_, detail) = rig.production_check().await;
            if detail.contains("nothing has changed") {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(
        rig.controller.backup().generations().expect("a read").len(),
        1
    );

    // A document changed in place makes the next one.
    let mut changed = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    changed.revision = 2;
    changed.storage.origin = Nullable::some(rig.served.origin().to_owned());
    kr_ipc::paths::write_owner_only_file(
        &kr_worker::config::document_path(&rig.host.environment()),
        kr_protocol::hostinfo::configuration::contents(&changed).as_bytes(),
    )
    .expect("the document");
    rig.controller.backup().signals().produce.notify_one();
    rig.until("the second generation is published", |rig| rig.published(2))
        .await;
    assert_eq!(
        rig.controller
            .backup()
            .setup()
            .expect("a read")
            .expect("a setup")
            .generation_counter,
        2
    );
}

/// The forms in which a document of the host's could carry `key`, as the bytes to look for in it:
/// the bytes themselves and their hexadecimal in either case; and base64 in either alphabet, which
/// puts three bytes in four characters, so that the characters standing for the key's whole groups
/// of three are the same wherever the key lies in a longer value. Which groups those are depends
/// on where the key starts, so each of the three ways it can start is looked for.
fn forms_of(key: &[u8]) -> Vec<(String, Vec<u8>)> {
    let hex = |upper: bool| -> Vec<u8> {
        key.iter()
            .map(|byte| {
                if upper {
                    format!("{byte:02X}")
                } else {
                    format!("{byte:02x}")
                }
            })
            .collect::<String>()
            .into_bytes()
    };
    let mut forms = vec![
        ("as bytes".to_owned(), key.to_vec()),
        ("in lower-case hexadecimal".to_owned(), hex(false)),
        ("in upper-case hexadecimal".to_owned(), hex(true)),
    ];
    for start in 0..3 {
        let whole = &key[start..start + (key.len() - start) / 3 * 3];
        let url = kr_protocol::scalars::to_base64url(whole);
        forms.push((
            format!("in base64url from its byte {start}"),
            url.clone().into_bytes(),
        ));
        forms.push((
            format!("in base64 from its byte {start}"),
            url.replace('-', "+").replace('_', "/").into_bytes(),
        ));
    }
    forms
}

/// How `key` is carried in `haystack`, in a form [`forms_of`] names or as serde writes a list of
/// bytes, a list of numbers, with any space between its items; nothing when it is not.
fn carried_in(haystack: &[u8], key: &[u8]) -> Option<String> {
    let found = |needle: &[u8], haystack: &[u8]| {
        !needle.is_empty()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle)
    };
    if let Some((form, _)) = forms_of(key)
        .into_iter()
        .find(|(_, needle)| found(needle, haystack))
    {
        return Some(form);
    }
    let compact: Vec<u8> = haystack
        .iter()
        .copied()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    let numbers = key
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",")
        .into_bytes();
    found(&numbers, &compact).then(|| "as a list of numbers".to_owned())
}

/// Every key of `kept` that is carried in an object of `clear`, as the object's label and the key's
/// name with the form. Each object is read on its own, so two with one name are two reads.
fn carried_keys(clear: &[(String, Vec<u8>)], kept: &[(String, Vec<u8>)]) -> Vec<String> {
    let mut found = Vec::new();
    for (label, bytes) in clear {
        for (name, key) in kept {
            if let Some(form) = carried_in(bytes, key) {
                found.push(format!("{label} holds the {name} {form}"));
            }
        }
    }
    found
}

/// The X25519 secret the key of a stored-envelope or notification-preview pair is made from a seed
/// as: the first half of the seed's SHA-512, which is what libsodium's `crypto_box_seed_keypair`
/// takes it to be. The case that uses it checks it against the public key the pair has.
fn x25519_secret_of(seed: &[u8]) -> Vec<u8> {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA512, seed).as_ref()[..32].to_vec()
}

/// KR-REQ-20.17, the host's own backup production only, and only what this case reads: a generation
/// the daemon makes holds the members the convention names, each of a kind the material table lets
/// a backup carry, and nothing the daemon makes or sends for it holds a private key this host keeps.
/// The host keeps two sets of four keys (transport, which is the reusable endpoint key;
/// authorisation, which is the control-signing key; stored envelope; and notification preview): the
/// controller identity that signs its workers' tokens, and the device keys it pairs with. It also
/// keeps a backup writer's key. The case reads all nine seeds from the secret store the daemon wrote
/// them to, and for the four X25519 keys (whose private key is made from the seed by a hash, so
/// that the seed is not the key) the private key too, checked against the public key the pair has.
/// It reads, each on its own: the descriptor as the host recorded it when it sealed the generation
/// (it is not encrypted); the manifest object decrypted whole, as a `ManifestPayload`, with the
/// signed manifest and every member key wrap (the sealed keys and the clear context fields of the
/// wraps among them), once as the bytes of its canonical encoding and once as the JSON a client
/// would see, with its wraps counted (one for each member and for the archive's one recipient, the
/// reader the case opens it as, so none is unused) and the keys they seal, which the reader
/// unwraps (the manifest's and each member's), read as well; each member's plaintext, so a member that shares a name
/// with another is read as well; the publication as the service holds it, with its descriptor, its
/// writer's key identifier, its time and its signature; and every request the daemon sent the
/// service, each body, the content beside it and the account token. It asserts the service holds no
/// object beyond the manifest and the members, and that the descriptor in the publication is the
/// one the host recorded. Each key is looked for as bytes, in hexadecimal of either case, in either
/// base64 alphabet wherever it lies in a longer value, and as a list of numbers. The controls are
/// the scan finding each form of a seed where one is put, in a member of the same name as another,
/// in the sealed key of a wrap and in a clear context field of one, in both encodings of the
/// payload; the session's own output in the session's member; the writer's key identifier in the
/// publication; and the manifest object's ciphertext in the contents the daemon sent, so the scan
/// reads what was sent. Not shown here: the stored bytes of the objects, which are read only as
/// the ciphertext the daemon sent (a key sealed inside them is read through the opened archive); the
/// parts of a request the stand-in does not keep (its headers other than the token, a query on its
/// path, the signature block, any member of the signed document other than its body, and the authentication requests, which the stand-in answers before it keeps a record); a key in a binary list of integers, split, reversed
/// or otherwise transformed; that a restore refuses a member under a reserved name or a revoked
/// grant, which the restore cases show; or the other data paths of backup and recovery material.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_generation_the_host_makes_holds_none_of_the_private_keys_the_host_keeps() {
    use kr_crypto::backup::{Material, may_back_up, member_material};
    use kr_protocol::pairing::KeyPurpose;

    let timer = HeldTimer::held();
    let mut closed = None;
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        closed = Some(closed_session(
            host,
            b"first line\r\nsecond line\r\n",
            9_000,
        ));
    })
    .await;
    let session = closed.expect("a closed session");
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.set_up();
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;
    let generation = opened_generation_as(
        &rig,
        1,
        &kr_crypto::backup::ArchiveReader::Device(&rig.device),
    );

    // The service holds the manifest and the members and nothing else of the archive, so the
    // objects read below are every object there is.
    assert_eq!(
        web.stored_objects(),
        generation.members.len() + 1,
        "the service holds an object that neither the manifest nor a member names"
    );

    // Every member is of a kind the table lets a backup carry.
    for (name, _) in &generation.members {
        let material = member_material(name).expect("a name the convention knows");
        assert!(
            matches!(
                material,
                Material::SessionData | Material::DeviceConfiguration
            ) && may_back_up(material).is_allowed(),
            "{name} is {material:?}, which a backup does not carry"
        );
    }

    // The private keys the host keeps, read from the secret store the daemon wrote them to: the
    // controller identity under the environment's own scope, and the device keys and the backup
    // writer's key under the scope the daemon pairs with.
    let store =
        open_store_in(&rig.host.environment().secrets_dir()).expect("the daemon's secret store");
    let identity_scope = rig.host.environment_id().to_string();
    let device_scope = kr_controller::service::net::device_key_scope(rig.host.environment_id());
    let mut kept = Vec::new();
    for (whose, scope) in [
        ("controller identity", &identity_scope),
        ("device", &device_scope),
    ] {
        for purpose in [
            KeyPurpose::Transport,
            KeyPurpose::Authorisation,
            KeyPurpose::StoredEnvelope,
            KeyPurpose::NotificationPreview,
        ] {
            let name = kr_crypto::store::SecretName::device_key(scope, purpose).expect("a name");
            let seed = store
                .store
                .get(&name)
                .expect("the store reads")
                .unwrap_or_else(|| panic!("the daemon kept a {whose} {purpose:?} key"));
            kept.push((format!("{whose} {purpose:?}"), seed.expose().to_vec()));
        }
        // The X25519 keys' private keys are made from their seeds, which the store does not hold:
        // each is the first half of the seed's hash, and the public key it gives is the pair's own.
        let pairs = kr_crypto::store::load_device_keys(store.store.as_ref(), scope)
            .expect("the store reads")
            .unwrap_or_else(|| panic!("the daemon kept a {whose} set of keys"));
        for (purpose, public) in [
            (
                KeyPurpose::StoredEnvelope,
                pairs.stored_envelope.public().as_bytes(),
            ),
            (
                KeyPurpose::NotificationPreview,
                pairs.notification_preview.public().as_bytes(),
            ),
        ] {
            let seed = &kept
                .iter()
                .find(|(name, _)| *name == format!("{whose} {purpose:?}"))
                .expect("the seed was read")
                .1;
            let secret = x25519_secret_of(seed);
            let derived = aws_lc_rs::agreement::PrivateKey::from_private_key(
                &aws_lc_rs::agreement::X25519,
                &secret,
            )
            .expect("an X25519 private key")
            .compute_public_key()
            .expect("its public key");
            assert_eq!(
                derived.as_ref(),
                public.as_slice(),
                "the {whose} {purpose:?} private key is the first half of its seed's hash"
            );
            kept.push((format!("{whose} {purpose:?} private (derived)"), secret));
        }
    }
    let writer = kr_crypto::store::SecretName::backup_writer(&device_scope).expect("a name");
    kept.push((
        "backup writer".to_owned(),
        store
            .store
            .get(&writer)
            .expect("the store reads")
            .expect("the daemon kept a backup writer key")
            .expose()
            .to_vec(),
    ));
    assert_eq!(
        kept.len(),
        13,
        "two sets of four seeds, the four X25519 private keys made from them and the writer's"
    );
    for (name, key) in &kept {
        assert!(key.len() >= 32, "the {name} key is a key, not a stub");
    }

    // The controls: the scan finds a key in each form it looks for, wherever the key lies in a
    // longer value, and reads an earlier object of a name another object has.
    let (_, probe) = &kept[0];
    let clean = (String::from("sessions/x.json"), b"{\"a\":1}".to_vec());
    // The bytes and the hexadecimal forms are made here and not by the scan's own list of forms,
    // so a form dropped from that list fails here.
    let lower: String = probe.iter().map(|byte| format!("{byte:02x}")).collect();
    for (form, needle) in [
        ("as bytes", probe.clone()),
        ("in lower-case hexadecimal", lower.clone().into_bytes()),
        (
            "in upper-case hexadecimal",
            lower.to_uppercase().into_bytes(),
        ),
    ] {
        let document = [b"{\"a\":\"".as_slice(), &needle, b"\"}"].concat();
        assert_eq!(
            carried_keys(
                &[(String::from("sessions/x.json"), document), clean.clone()],
                &kept[..1]
            )
            .len(),
            1,
            "the scan misses a key {form}"
        );
    }
    for alphabet in ["base64url", "base64"] {
        for before in 0..3 {
            let mut longer = vec![0x5a_u8; before];
            longer.extend_from_slice(probe);
            longer.extend_from_slice(b"tail");
            let encoded = kr_protocol::scalars::to_base64url(&longer);
            let encoded = if alphabet == "base64" {
                encoded.replace('-', "+").replace('_', "/")
            } else {
                encoded
            };
            let value = format!("{{\"k\":\"{encoded}\"}}").into_bytes();
            assert!(
                carried_in(&value, probe).is_some(),
                "the scan misses a key inside a longer {alphabet} value that starts {before} \
                 bytes before it"
            );
        }
    }
    let list = format!(
        "{{\"k\":[\n  {}\n]}}",
        probe
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",\n  ")
    )
    .into_bytes();
    assert_eq!(
        carried_in(&list, probe).as_deref(),
        Some("as a list of numbers")
    );
    let earlier = (String::from("sessions/x.json"), probe.clone());
    assert_eq!(
        carried_keys(&[earlier, clean], &kept[..1]).len(),
        1,
        "the scan reads an earlier object that a later one shares its name with"
    );
    let output = b"first line\r\nsecond line\r\n";
    let session_member = format!("sessions/{session}.json");
    assert!(
        carried_in(
            &generation
                .members
                .iter()
                .find(|(name, _)| *name == session_member)
                .expect("the session's member")
                .1,
            output
        )
        .is_some(),
        "the scan does not read the session's member"
    );

    // The manifest object whole: an unused wrap that holds a key, in its sealed key or in a clear
    // context field, is found in both encodings of the payload.
    let wraps = &generation.payload.member_key_wraps;
    assert!(!wraps.is_empty(), "the manifest object holds wraps");
    let probe_hash: [u8; 32] = probe.as_slice().try_into().expect("a 32-byte seed");
    for (where_, in_the_sealed_key) in [
        ("the sealed key of an unused wrap", true),
        ("a clear context field of an unused wrap", false),
    ] {
        let mut planted = generation.payload.clone();
        let mut unused = wraps[0].clone();
        if in_the_sealed_key {
            unused.ciphertext = kr_protocol::scalars::Bytes::new(probe.clone());
        } else {
            unused.context.encrypted_object_hash =
                kr_protocol::scalars::Digest256::from_bytes(probe_hash);
        }
        planted.member_key_wraps.push(unused);
        let encodings = payload_encodings(&planted);
        assert_eq!(encodings.len(), 2);
        assert_eq!(
            carried_keys(&encodings, &kept[..1]).len(),
            2,
            "the scan of the manifest object misses a key in {where_}"
        );
    }
    assert_eq!(
        carried_keys(&payload_encodings(&generation.payload), &kept[..1]).len(),
        0,
        "the unplanted payload carries the key the controls plant"
    );

    // The publication as the service holds it, and the descriptor in it.
    let publication = web
        .publication(&archive_id().to_string(), 1)
        .expect("the service holds the publication");
    let held_publication: kr_protocol::archive::BackupGenerationPublication =
        serde_json::from_value(publication.clone()).expect("a publication");
    assert_eq!(
        kr_cbor::to_canonical_vec(&held_publication.payload.descriptor)
            .expect("a descriptor encodes"),
        generation.descriptor,
        "the service holds the descriptor the host recorded"
    );
    let publication = serde_json::to_vec(&publication).expect("a publication encodes");
    assert!(
        carried_in(&publication, rig.writer.key_id().as_bytes()).is_some(),
        "the scan does not read the publication's writer"
    );

    // No wrap is unused: the manifest object holds one wrap for each member and each recipient the
    // descriptor wraps the manifest key for, and no other, so a wrap sealed to the recovery
    // recipient that is not the key of a member would make a count or a pair wrong.
    let recipients: Vec<_> = held_publication
        .payload
        .descriptor
        .manifest_key_wraps
        .iter()
        .map(|wrap| wrap.context.recipient_key_id)
        .collect();
    assert_eq!(
        recipients,
        [rig.device.key_id()],
        "the archive has one recipient, the reader the case opens it as, so the case opens every wrap"
    );
    let objects = &generation.payload.manifest.manifest.objects;
    assert_eq!(
        wraps.len(),
        objects.len() * recipients.len(),
        "the manifest object holds a wrap that is not for a member and a recipient of the archive"
    );
    for entry in objects {
        for recipient in &recipients {
            let wanted = wraps
                .iter()
                .filter(|wrap| {
                    wrap.context.object_id == entry.object.object_id
                        && wrap.context.recipient_key_id == *recipient
                })
                .count();
            assert_eq!(wanted, 1, "one wrap for each member and recipient");
        }
    }
    // The keys the wraps seal, as the reader unwraps them: the manifest's and each member's.
    let sealed = keys_sealed_for(
        &kr_crypto::backup::ArchiveReader::Device(&rig.device),
        daemon_producer(&rig.host).public(),
        &held_publication.payload.descriptor,
        &generation.payload,
    );
    assert_eq!(
        sealed.len(),
        1 + objects.len(),
        "the manifest's key and the key of each member"
    );

    // Every request the daemon sent the service: the document, the content beside it, the token.
    let mut sent = Vec::new();
    for (at, arrived) in web.arrived().iter().enumerate() {
        let to = format!("request {at} to {}", arrived.path);
        sent.push((
            format!("the body of {to}"),
            serde_json::to_vec(&arrived.body).expect("a body encodes"),
        ));
        if let Some(content) = &arrived.content {
            sent.push((format!("the content of {to}"), content.clone()));
        }
        if let Some(token) = &arrived.token {
            sent.push((format!("the token of {to}"), token.clone().into_bytes()));
        }
    }
    let manifest_object = web
        .stored(
            &archive_id().to_string(),
            &held_publication
                .payload
                .descriptor
                .encrypted_manifest
                .object_id
                .to_string(),
        )
        .expect("the service holds the manifest object");
    assert!(
        sent.iter().any(|(_, bytes)| bytes
            .windows(manifest_object.len())
            .any(|window| window == manifest_object.as_slice())),
        "the scan does not read the contents the daemon sent"
    );

    // Everything the generation is, each read on its own.
    let mut clear = vec![
        (
            "the descriptor the host recorded".to_owned(),
            generation.descriptor.clone(),
        ),
        ("the publication the service holds".to_owned(), publication),
    ];
    assert!(!clear[0].1.is_empty() && !clear[1].1.is_empty());
    clear.extend(payload_encodings(&generation.payload));
    clear.extend(sealed);
    clear.extend(
        generation
            .members
            .iter()
            .map(|(name, bytes)| (format!("the member {name}"), bytes.clone())),
    );
    clear.extend(sent);
    assert_eq!(
        carried_keys(&clear, &kept),
        Vec::<String>::new(),
        "something the host made or sent for the generation holds a private key the host keeps"
    );
}

/// The manifest object's payload in the two encodings a scan reads it in: the canonical bytes it was
/// sealed as, and the JSON a client sees.
fn payload_encodings(payload: &kr_protocol::archive::ManifestPayload) -> Vec<(String, Vec<u8>)> {
    vec![
        (
            "the manifest object as canonical bytes".to_owned(),
            kr_cbor::to_canonical_vec(payload).expect("a payload encodes"),
        ),
        (
            "the manifest object as JSON".to_owned(),
            serde_json::to_vec(payload).expect("a payload encodes"),
        ),
    ]
}

/// A journal of an earlier build for a closed session, at the schema that build wrote: with the
/// session's own record in it, or with none where `with_the_session` is false.
fn journal_of_an_earlier_build(
    host: &kr_ipc::testing::TempHost,
    session_id: kr_protocol::ids::SessionId,
    with_the_session: bool,
) {
    use kr_protocol::ids::SessionEpoch;
    use kr_protocol::session::{
        Dimensions, DisplayNumber, SessionState, SessionSummary, ShellMode,
    };

    let path = host.environment().journal_database(session_id);
    std::fs::create_dir_all(path.parent().expect("a directory")).expect("the directory");
    let mut journal = kr_worker::journal::Journal::open(&path).expect("the journal opens");
    if with_the_session {
        journal
            .record_session(&SessionSummary {
                session_id,
                session_epoch: SessionEpoch::V1,
                environment_id: host.environment_id(),
                display_number: DisplayNumber::new(1),
                state: SessionState::Live,
                shell_mode: ShellMode::NativeCompat,
                shell_path: "/bin/sh".to_owned(),
                cwd: "/recovered".to_owned(),
                worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
                desktop: kr_protocol::identity::DesktopBinding::none(),
                created_at_ms: TimestampMs::new(1_000),
                dimensions: Dimensions::new(80, 24),
                attachment_count: kr_protocol::scalars::U64::new(1),
                application_state: Nullable::null(),
                root_process: Nullable::null(),
                closure: Nullable::null(),
                environment_sources: None,
                root: None,
                application: None,
            })
            .expect("records the session");
    }
    drop(journal);
    rusqlite::Connection::open(&path)
        .expect("opens the store")
        .execute_batch(
            "DROP TABLE privacy;
             DROP TABLE outbox;
             DROP TABLE outbox_cursors;
             DROP TABLE journal_gaps;
             UPDATE schema_version SET version = 3;",
        )
        .expect("puts it back to the earlier shape");
}

/// KR-REQ-24.18: a session whose journal is of an earlier schema, and cannot be brought forward
/// while another recovery holds the session, is packed with the summary the closure alone gives.
/// A day on, with the session free, the generation is made again with what the session's own
/// record says, however little else changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_packed_while_its_journal_was_held_back_is_packed_again_once_it_can_be_read() {
    use kr_protocol::session::DisplayNumber;

    let timer = HeldTimer::held();
    let mut closed = None;
    let mut recovery = None;
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        let session = closed_session(host, b"a session\r\n", 9_000);
        journal_of_an_earlier_build(host, session, true);
        recovery = Some(
            kr_controller::archive::ArchiveService::new(host.environment())
                .take_ownership(
                    session,
                    DisplayNumber::new(1),
                    &kr_ipc::identity::ended_process_identity(4_000_031),
                )
                .expect("a recovery holds the session"),
        );
        closed = Some(session);
    })
    .await;
    let session = closed.expect("a closed session");
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.set_up();
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;
    let cwd_of = |members: &std::collections::BTreeMap<String, Vec<u8>>| {
        let document: serde_json::Value =
            serde_json::from_slice(&members[&format!("sessions/{session}.json")])
                .expect("a session export");
        document["session"]["cwd"].clone()
    };
    assert!(
        cwd_of(&opened_members(&rig, 1)).is_null(),
        "built from the closure alone while another recovery holds the session"
    );

    drop(recovery);
    timer.advance_day(Duration::from_secs(25 * 3600));
    timer.run_by_itself();
    rig.controller.backup().signals().produce.notify_one();
    rig.until("the second generation is published", |rig| rig.published(2))
        .await;
    assert_eq!(
        cwd_of(&opened_members(&rig, 2)),
        "/recovered",
        "and made again from the session's own record once nothing holds it"
    );
}

/// KR-REQ-24.18: a session whose journal is of an earlier schema, and cannot be brought forward
/// while another recovery holds the session, is packed with the summary the closure alone gives.
/// When the hold lifts and the journal then holds no record of the session, the summary packed is
/// the same one, so the generation is not made again: what is packed has not changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_packed_while_held_back_is_not_packed_again_when_its_journal_holds_no_session() {
    use kr_protocol::session::DisplayNumber;

    let timer = HeldTimer::held();
    let mut closed = None;
    let mut recovery = None;
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        let session = closed_session(host, b"a session\r\n", 9_000);
        journal_of_an_earlier_build(host, session, false);
        recovery = Some(
            kr_controller::archive::ArchiveService::new(host.environment())
                .take_ownership(
                    session,
                    DisplayNumber::new(1),
                    &kr_ipc::identity::ended_process_identity(4_000_033),
                )
                .expect("a recovery holds the session"),
        );
        closed = Some(session);
    })
    .await;
    assert!(closed.is_some(), "a closed session");
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.set_up();
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;

    // The hold lifts, and a day on the pass finds the journal brought forward with no record of
    // the session in it.
    drop(recovery);
    timer.advance_day(Duration::from_secs(25 * 3600));
    timer.run_by_itself();
    let looked = *rig.controller.production_looks().borrow();
    rig.controller.backup().signals().produce.notify_one();
    rig.production_looked(looked + 1).await;
    rig.production_says("nothing has changed").await;
    assert_eq!(
        rig.controller.backup().generations().expect("a read").len(),
        1,
        "the closure-only summary packed is the one the journal gives, so nothing is made again"
    );
}

/// KR-REQ-24.18: a session whose journal is of an earlier schema and whose migration fails is packed
/// with the summary the closure alone gives. Once the migration can be made, the generation is made
/// again with what the session's own record says, however little else changed.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_whose_journal_failed_to_migrate_is_packed_again_once_it_migrates() {
    use std::os::unix::fs::PermissionsExt as _;

    let timer = HeldTimer::held();
    let mut closed = None;
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        let session = closed_session(host, b"a session\r\n", 9_000);
        journal_of_an_earlier_build(host, session, true);
        let path = host.environment().journal_database(session);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400))
            .expect("the journal is made read-only");
        assert!(
            kr_worker::journal::Journal::open(&path).is_err(),
            "an account that ignores file permissions cannot make this migration fail"
        );
        closed = Some(session);
    })
    .await;
    let session = closed.expect("a closed session");
    let journal = rig.host.environment().journal_database(session);
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.set_up();
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;
    let cwd_of = |members: &std::collections::BTreeMap<String, Vec<u8>>| {
        let document: serde_json::Value =
            serde_json::from_slice(&members[&format!("sessions/{session}.json")])
                .expect("a session export");
        document["session"]["cwd"].clone()
    };
    assert!(
        cwd_of(&opened_members(&rig, 1)).is_null(),
        "built from the closure alone while the migration fails"
    );

    // The files beside the journal were made with its read-only mode by the looks that failed.
    for suffix in ["", "-wal", "-shm"] {
        let mut name = journal.as_os_str().to_owned();
        name.push(suffix);
        let file = std::path::PathBuf::from(name);
        if file.exists() {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
                .expect("the journal can be written again");
        }
    }
    timer.advance_day(Duration::from_secs(25 * 3600));
    timer.run_by_itself();
    rig.controller.backup().signals().produce.notify_one();
    rig.until("the second generation is published", |rig| rig.published(2))
        .await;
    assert_eq!(
        cwd_of(&opened_members(&rig, 2)),
        "/recovered",
        "and made again from the session's own record once the migration can be made"
    );
}

/// The sizes a generation is held to are the convention's, which a restore accepts: an external
/// fact the producer and the restore must agree on, so the production value is written out here.
#[test]
fn the_producers_bounds_are_the_conventions() {
    assert_eq!(
        kr_controller::service::ProducerBounds::PRODUCTION,
        kr_controller::service::ProducerBounds {
            session_member_bytes: 192 * 1024 * 1024,
            configuration_member_bytes: 1024 * 1024,
            total_bytes: 3 * 512 * 1024 * 1024,
            members: 4096,
            disk_reserve_bytes: 1024 * 1024 * 1024,
        }
    );
}

/// Over the count the convention allows, the sessions after the newest ones that fit are left out of
/// the generation, and `kr doctor` says so. The bound is lowered through the same path production
/// takes. The control is the same host with both sessions inside the bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sessions_past_the_member_bound_are_left_out_and_the_doctor_says_so() {
    let timer = HeldTimer::held();
    let mut closed = Vec::new();
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        closed.push(closed_session(host, b"the older session\r\n", 8_000));
        closed.push(closed_session(host, b"the newer session\r\n", 9_000));
    })
    .await;
    let newer = closed[1];
    rig.controller
        .lower_producer_bounds(kr_controller::service::ProducerBounds {
            members: 2,
            ..kr_controller::service::ProducerBounds::PRODUCTION
        });
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.set_up();
    rig.until("the generation is published", |rig| rig.published(1))
        .await;
    let members = opened_members(&rig, 1);
    let names: Vec<&String> = members.keys().collect();
    assert_eq!(
        names,
        [
            &"host/configuration.json".to_owned(),
            &format!("sessions/{newer}.json")
        ]
    );
    let (_, detail) = rig.production_check().await;
    assert!(
        detail.contains("1 closed sessions were left out"),
        "{detail}"
    );
}

/// KR-REQ-24.27: nothing is read or made while privacy mode is on, whatever the setup says, and a
/// generation follows when it is off again. A setup made while it is on is allowed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_made_while_privacy_mode_is_on_and_a_generation_follows_when_it_is_off() {
    let timer = HeldTimer::held();
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        closed_session(host, b"a session\r\n", 9_000);
    })
    .await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    assert!(rig.set_privacy(true).await);
    rig.set_up();
    within("the producer finds privacy mode on", async {
        loop {
            let (_, detail) = rig.production_check().await;
            if detail.contains("privacy mode is on") {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
        rig.controller
            .backup()
            .generations()
            .expect("a read")
            .is_empty(),
        "nothing was made"
    );
    assert!(web.arrived().iter().all(|arrived| arrived.path != CREATE));

    within("privacy mode is turned off", async {
        while !rig.set_privacy(false).await {
            tokio::task::yield_now().await;
        }
    })
    .await;
    rig.until("a generation is published", |rig| rig.published(1))
        .await;
}

/// KR-REQ-24.27 and KR-REQ-24.28: a session that closed on this host and went into a generation is
/// settled when privacy mode is turned on. The registry records its end and no journal exists, as
/// for a worker that was lost; the output it kept is removed, and the change reports complete. The
/// control is the generation made before, which holds the session's output.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn privacy_mode_turned_on_settles_a_closed_session_a_generation_holds() {
    let timer = HeldTimer::held();
    let mut closed = None;
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        closed = Some(closed_session(host, b"a session\r\n", 9_000));
    })
    .await;
    let session = closed.expect("a closed session");
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.set_up();
    rig.until("a generation is published", |rig| rig.published(1))
        .await;
    assert!(
        opened_members(&rig, 1).contains_key(&format!("sessions/{session}.json")),
        "the control: the generation holds the session"
    );
    let segments = || {
        std::fs::read_dir(rig.host.environment().session_spool(session))
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "out"))
                    .count()
            })
            .unwrap_or(0)
    };
    assert!(
        segments() > 0,
        "the control: the session's output is on the disk"
    );

    // The answer to the change is where the person is told what is left to do, so it says the
    // session is settled, and not that it is owed.
    let answer = rig.set_privacy_answered(true).await;
    assert!(
        answer.sessions.is_empty(),
        "the session is settled when the change is answered: {:?}",
        answer.sessions
    );
    assert_eq!(segments(), 0, "the output is gone");
    within("the change taking effect", async {
        while !rig.privacy_complete().await {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

/// The members together never pass the total a restore accepts, the configuration among them: it
/// is counted first, and a session that no longer fits beside it is left out whole. The total here
/// takes the session and the configuration each alone, and not both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_configuration_is_counted_in_the_total_a_restore_accepts() {
    let timer = HeldTimer::held();
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        closed_session(host, b"a session\r\n", 9_000);
    })
    .await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.set_up();
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;
    let first = opened_members(&rig, 1);
    assert_eq!(first.len(), 2, "the control: both fit under the convention");
    let session: u64 = first
        .iter()
        .filter(|(name, _)| name.starts_with("sessions/"))
        .map(|(_, member)| member.len() as u64)
        .sum();
    let configuration = first["host/configuration.json"].len() as u64;

    // A day on and a changed document (of the same length): the next generation may hold the
    // session or the configuration, and not both.
    rig.controller
        .lower_producer_bounds(kr_controller::service::ProducerBounds {
            total_bytes: session + configuration - 1,
            ..kr_controller::service::ProducerBounds::PRODUCTION
        });
    let mut changed = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    changed.revision = 2;
    changed.storage.origin = Nullable::some(rig.served.origin().to_owned());
    assert_eq!(
        kr_protocol::hostinfo::configuration::contents(&changed).len() as u64,
        configuration,
        "the document keeps its length"
    );
    kr_ipc::paths::write_owner_only_file(
        &kr_worker::config::document_path(&rig.host.environment()),
        kr_protocol::hostinfo::configuration::contents(&changed).as_bytes(),
    )
    .expect("the document");
    timer.advance_day(Duration::from_secs(25 * 3600));
    rig.controller.backup().signals().produce.notify_one();
    timer.run_by_itself();
    rig.until("the second generation is published", |rig| rig.published(2))
        .await;
    let second = opened_members(&rig, 2);
    assert_eq!(
        second.keys().collect::<Vec<_>>(),
        ["host/configuration.json"],
        "the session no longer fits beside the configuration and is left out whole"
    );
    assert!(
        second
            .values()
            .map(|member| member.len() as u64)
            .sum::<u64>()
            < session + configuration
    );
}

/// Whether this user can write to a directory whose mode forbids it, as a superuser can: a test
/// that makes a write fail by a directory's mode has nothing to show then.
#[cfg(unix)]
fn can_write_through_a_forbidding_mode(directory: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o500))
        .expect("the directory is made read-only");
    let probe = directory.join("probe");
    let writes = std::fs::File::create(&probe).is_ok();
    let _ = std::fs::remove_file(&probe);
    if writes {
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
            .expect("the directory is writable again");
    }
    writes
}

#[cfg(unix)]
fn allow_writing(directory: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
        .expect("the directory is writable again");
}

/// A pass that fails waits out its delay before it looks again: the end of a pass does not wake
/// the producer. The directory the pass staged in is writable again by the time it could look, so a
/// pass that began at once would succeed and the test would see the generation.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_that_fails_waits_before_it_looks_again() {
    let timer = HeldTimer::held();
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        closed_session(host, b"a session\r\n", 9_000);
    })
    .await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.production_looked(1).await;
    let staging = rig.controller.backup().staging_root();
    if can_write_through_a_forbidding_mode(&staging) {
        return;
    }
    rig.set_up();
    rig.production_looked(2).await;
    let (_, detail) = rig.production_check().await;
    assert!(detail.contains("the last pass failed"), "{detail}");
    allow_writing(&staging);
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        *rig.controller.production_looks().borrow(),
        2,
        "the producer looked again before its delay was over"
    );
    assert!(
        rig.controller
            .backup()
            .generations()
            .expect("a read")
            .is_empty()
    );

    // The delay ends, and the next pass makes the generation.
    timer.run_by_itself();
    rig.until("the generation is published", |rig| rig.published(1))
        .await;
}

/// No new generation is staged while the ciphertext of a finished one is still on the disk, and the
/// doctor says why; once it is released the next one is made. An unlink that fails stands for the
/// ciphertext that cannot be released.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_generation_is_staged_while_a_finished_ones_ciphertext_is_still_on_the_disk() {
    let timer = HeldTimer::held();
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        closed_session(host, b"a session\r\n", 9_000);
    })
    .await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    // Nothing to pack, so the producer leaves the first generation to the test.
    let nothing = kr_controller::service::ProducerBounds {
        configuration_member_bytes: 0,
        members: 0,
        ..kr_controller::service::ProducerBounds::PRODUCTION
    };
    rig.controller.lower_producer_bounds(nothing);
    rig.set_up();
    rig.production_looked(2).await;
    let (_, detail) = rig.production_check().await;
    assert!(detail.contains("no closed session"), "{detail}");

    web.fail(PART, 1, Moment::Slow);
    rig.admit_to_an_enrolled_archive(1, &[(1, plaintext(2048))]);
    within("the part is on its way", web.requests_reach(PART, 1)).await;
    let staging = rig.controller.backup().staging_root();
    let directory = std::fs::read_dir(&staging)
        .expect("the staging directory")
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.is_dir())
        .expect("the generation's directory");
    if can_write_through_a_forbidding_mode(&directory) {
        web.release_held();
        return;
    }
    web.release_held();
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;
    let staged = walk(&staging);
    assert!(staged > 0, "its ciphertext cannot be released");

    // Now there is something to pack, a day on.
    rig.controller
        .lower_producer_bounds(kr_controller::service::ProducerBounds::PRODUCTION);
    timer.advance_day(Duration::from_secs(25 * 3600));
    rig.production_looked_afresh().await;
    let (status, _) = rig.production_says("still on this host's disk").await;
    assert_eq!(status, DoctorStatus::Warning);
    assert_eq!(walk(&staging), staged, "nothing new was staged");
    assert_eq!(
        rig.controller.backup().generations().expect("a read").len(),
        1
    );

    // The directory can be written again; the release goes through and the next generation follows.
    allow_writing(&directory);
    timer.run_by_itself();
    rig.until("the second generation is published", |rig| rig.published(2))
        .await;
}

/// KR-REQ-24.28: privacy mode turned on while a pass is between two writes waits for the pass: the backup part
/// of the cleanup is reported outstanding and privacy mode is not turned off until the pass has
/// stopped and taken away what it wrote, and the generation that follows holds nothing from the
/// private time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn privacy_mode_turned_on_between_two_writes_of_a_pass_waits_for_the_pass() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.production_looked(1).await;
    let staging = rig.controller.backup().staging_root();
    let pause = rig.controller.pause_the_next_pass_after_its_first_member();
    rig.set_up();
    within("the pass has staged its first member", pause.reached()).await;
    assert!(walk(&staging) > 0, "the pass wrote a file");

    assert!(rig.set_privacy(true).await, "privacy mode is turned on");
    let backup_outstanding = |report: &PrivacyReport| match &report.completion {
        PrivacyCompletion::Complete => false,
        PrivacyCompletion::Reconciling { outstanding }
        | PrivacyCompletion::Unavailable { outstanding, .. } => outstanding
            .iter()
            .any(|work| work.subsystem == kr_controller::backup::SUBSYSTEM_NAME),
    };
    assert!(
        backup_outstanding(&rig.privacy_report().await),
        "the backup cleanup is not complete while the pass can still write"
    );
    assert!(
        !rig.set_privacy(false).await,
        "privacy mode is not turned off while its cleanup is unfinished"
    );

    pause.resume();
    within("the backup cleanup completes", async {
        while backup_outstanding(&rig.privacy_report().await) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(walk(&staging), 0, "the pass took away what it wrote");
    assert!(
        rig.controller
            .backup()
            .generations()
            .expect("a read")
            .is_empty(),
        "nothing was admitted"
    );
    assert!(rig.privacy_complete().await);

    assert!(rig.set_privacy(false).await, "privacy mode is turned off");
    rig.until("a generation follows", |rig| rig.published(1))
        .await;
}

/// A daemon that stops tells a pass that is between two writes to stop: the pass writes no more,
/// takes away what it wrote and admits nothing, so ending the process never waits for it to read
/// and seal the rest of its members.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_between_two_writes_stops_when_the_daemon_is_told_to_stop() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.production_looked(1).await;
    let staging = rig.controller.backup().staging_root();
    let pause = rig.controller.pause_the_next_pass_after_its_first_member();
    rig.set_up();
    within("the pass has staged its first member", pause.reached()).await;
    assert!(walk(&staging) > 0, "the pass wrote a file");

    drop(rig.controller.stop_backup_production_when_dropped());
    pause.resume();
    within("the pass takes away what it wrote", async {
        while rig.controller.backup().production_running() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(walk(&staging), 0);
    assert!(
        rig.controller
            .backup()
            .generations()
            .expect("a read")
            .is_empty(),
        "nothing was admitted"
    );
}

/// A pass that would leave the disk its staging directory is on with less than its reserve free
/// stages nothing, and the doctor says why. The control is the same host with the reserve at what
/// the disk can give.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_that_would_fill_the_disk_stages_nothing() {
    let timer = HeldTimer::held();
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        closed_session(host, b"a session\r\n", 9_000);
    })
    .await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.production_looked(1).await;
    rig.controller
        .lower_producer_bounds(kr_controller::service::ProducerBounds {
            disk_reserve_bytes: u64::MAX / 2,
            ..kr_controller::service::ProducerBounds::PRODUCTION
        });
    rig.set_up();
    rig.production_looked(2).await;
    let (status, detail) = rig.production_check().await;
    assert_eq!(status, DoctorStatus::Warning);
    assert!(detail.contains("too little room"), "{detail}");
    assert!(
        rig.controller
            .backup()
            .generations()
            .expect("a read")
            .is_empty()
    );
    assert_eq!(walk(&rig.controller.backup().staging_root()), 0);

    rig.controller
        .lower_producer_bounds(kr_controller::service::ProducerBounds::PRODUCTION);
    timer.run_by_itself();
    rig.until("the generation is published", |rig| rig.published(1))
        .await;
}

/// The files of one closed session's spool, which the test makes unreadable and readable again.
#[cfg(unix)]
fn set_spool_mode(
    host: &kr_ipc::testing::TempHost,
    session: kr_protocol::ids::SessionId,
    mode: u32,
) {
    use std::os::unix::fs::PermissionsExt as _;

    let spool = host.environment().session_spool(session);
    for entry in std::fs::read_dir(&spool).expect("the spool").flatten() {
        if entry.path().is_file() {
            std::fs::set_permissions(entry.path(), std::fs::Permissions::from_mode(mode))
                .expect("the file's mode");
        }
    }
}

/// A closed session whose spool cannot be read is left out of a generation and counted in what the
/// generation was made from like every other: two days on, with nothing changed, no second
/// generation is made, however long the spool stays unreadable. Once the spool reads, the next day's
/// look makes the generation that holds the session. The control is the same host with the spool
/// readable, which packs it at once.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_cannot_be_read_makes_no_generation_each_day_and_is_tried_again() {
    let timer = HeldTimer::held();
    let mut closed = None;
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        let session = closed_session(host, b"a session\r\n", 9_000);
        set_spool_mode(host, session, 0o000);
        closed = Some(session);
    })
    .await;
    let session = closed.expect("a closed session");
    let spool = rig.host.environment().session_spool(session);
    let readable = std::fs::read_dir(&spool)
        .expect("the spool")
        .flatten()
        .any(|entry| std::fs::File::open(entry.path()).is_ok());
    if readable {
        // A user that reads anywhere (root): the failure cannot be made.
        return;
    }
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.set_up();
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;
    let first = opened_members(&rig, 1);
    assert_eq!(
        first.keys().collect::<Vec<_>>(),
        ["host/configuration.json"],
        "the session that cannot be read is left out"
    );
    // The producer says why once its pass has returned, which the carrier does not wait for before
    // it publishes the generation.
    let (_, detail) = rig.production_says("could not be read").await;
    assert!(detail.contains("could not be read"), "{detail}");

    // Two days on, nothing changed: no second generation, and the doctor still says why.
    for _ in 0..2 {
        timer.advance_day(Duration::from_secs(25 * 3600));
        rig.production_looked_afresh().await;
        let (_, detail) = rig.production_says("nothing has changed").await;
        assert!(detail.contains("could not be read"), "{detail}");
        assert_eq!(
            rig.controller.backup().generations().expect("a read").len(),
            1,
            "a spool that stays unreadable makes no generation"
        );
    }

    // The spool reads again: the next day's look finds it and makes the generation.
    set_spool_mode(&rig.host, session, 0o600);
    timer.advance_day(Duration::from_secs(25 * 3600));
    timer.run_by_itself();
    rig.controller.backup().signals().produce.notify_one();
    rig.until("the second generation is published", |rig| rig.published(2))
        .await;
    let second = opened_members(&rig, 2);
    assert!(
        second.contains_key(&format!("sessions/{session}.json")),
        "the session is in the generation made once it could be read"
    );
}

// ---------------------------------------------------------------------------------------------
// The owner sets backups up.
// ---------------------------------------------------------------------------------------------

/// What the owner's command sends and reads, as the daemon is asked.
impl Rig {
    /// What `kr backup setup` would send for `archive`: a kit, the sealed bundle and the call, built
    /// from the keys `backup.status` names.
    fn prepared_setup(
        &self,
        archive: ArchiveId,
        replace: bool,
    ) -> kr_client::recovery::PreparedSetup {
        let producer = daemon_producer(&self.host);
        kr_client::recovery::prepare_setup(&kr_client::recovery::SetupInputs {
            origin: &self.origin(),
            archive_id: archive,
            writer: (self.writer.key_id(), *self.writer.public()),
            producer: (producer.key_id(), *producer.public()),
            enabled_at_ms: kr_ipc::now_ms(),
            replace,
        })
        .expect("a setup is prepared")
    }

    /// `backup.enable`, as the command's connection makes it.
    async fn enable(&self, params: &BackupEnableParams) -> BackupEnableResult {
        enable_at(&self.client_endpoint, self.host.environment_id(), params).await
    }

    /// `backup.enable` in a task of its own, for a call the test watches while it runs.
    fn enable_in_the_background(
        &self,
        params: &BackupEnableParams,
    ) -> tokio::task::JoinHandle<BackupEnableResult> {
        let endpoint = self.client_endpoint.clone();
        let environment = self.host.environment_id();
        let params = params.clone();
        tokio::spawn(async move { enable_at(&endpoint, environment, &params).await })
    }

    /// `backup.enable` in a task of its own, for a call the test watches while it runs and which
    /// the daemon may refuse.
    fn enable_outcome_in_the_background(
        &self,
        params: &BackupEnableParams,
    ) -> tokio::task::JoinHandle<Result<BackupEnableResult, ProtocolError>> {
        let endpoint = self.client_endpoint.clone();
        let environment = self.host.environment_id();
        let params = params.clone();
        tokio::spawn(async move { enable_outcome_at(&endpoint, environment, &params).await })
    }

    /// `backup.status`.
    async fn backup_status(&self) -> BackupStatusResult {
        status_at(&self.client_endpoint).await
    }

    /// `backup.status` in a task of its own, for a read the test holds while it runs.
    fn status_in_the_background(&self) -> tokio::task::JoinHandle<BackupStatusResult> {
        let endpoint = self.client_endpoint.clone();
        tokio::spawn(async move { status_at(&endpoint).await })
    }

    /// Has the carrier look at its work `count` times, and waits until it has. The waits are on
    /// the passes the carrier finishes, and not on a number of turns of the scheduler.
    async fn carrier_passes(&self, count: u64) {
        let mut passes = self
            .controller
            .backup_runtime()
            .expect("a carrier")
            .passes();
        let before = *passes.borrow_and_update();
        for step in 1..=count {
            self.controller.backup().signals().work.notify_one();
            within("the carrier's pass", async {
                while *passes.borrow_and_update() < before + step {
                    passes.changed().await.expect("the carrier is running");
                }
            })
            .await;
        }
    }

    /// The paths of the requests the stand-in has been given, in order, from `from` on.
    fn requested_since(&self, from: usize) -> Vec<String> {
        self.served.web().arrived()[from..]
            .iter()
            .map(|arrived| arrived.path.clone())
            .collect()
    }

    /// The enrolments the stand-in has been given, which a setup sends, and not the publications
    /// the carrier sends to the same path.
    fn enrolments(&self) -> Vec<serde_json::Value> {
        self.served
            .web()
            .arrived()
            .into_iter()
            .filter(|arrived| arrived.path == MANIFEST)
            .filter_map(|arrived| arrived.body.get("enrol").cloned())
            .collect()
    }
}

async fn status_at(endpoint: &kr_ipc::paths::Endpoint) -> BackupStatusResult {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    client
        .request(Method::BackupStatus, &BackupStatusParams {})
        .await
        .expect("the call reaches the daemon")
        .expect("backup.status is served on the local socket")
        .to_typed()
        .expect("a result of the declared shape")
}

async fn enable_at(
    endpoint: &kr_ipc::paths::Endpoint,
    environment: kr_protocol::ids::EnvironmentId,
    params: &BackupEnableParams,
) -> BackupEnableResult {
    enable_outcome_at(endpoint, environment, params)
        .await
        .expect("backup.enable answers")
}

/// `backup.enable`, as the daemon ended it: one of its answers, or its refusal.
async fn enable_outcome_at(
    endpoint: &kr_ipc::paths::Endpoint,
    environment: kr_protocol::ids::EnvironmentId,
    params: &BackupEnableParams,
) -> Result<BackupEnableResult, ProtocolError> {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    client
        .mutate(
            Method::BackupEnable,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(environment),
            params,
        )
        .await
        .expect("the call reaches the daemon")
        .map(|answer| answer.to_typed().expect("a result of the declared shape"))
}

fn archive_two() -> ArchiveId {
    ArchiveId::new(Uuid::from_bytes([0x22; 16]))
}

/// A host with no setup, no enrolment and backup storage off, and a closed session to back up.
async fn a_host_to_set_up(timer: &Arc<HeldTimer>) -> (Rig, kr_protocol::ids::SessionId) {
    a_host_to_set_up_on(timer, Clocks::system()).await
}

/// As [`a_host_to_set_up`], on a continuous clock the test moves by hand, which it is given beside
/// the host.
async fn a_host_to_set_up_on_a_clock(
    timer: &Arc<HeldTimer>,
) -> (Rig, kr_protocol::ids::SessionId, ManualClock) {
    let clock = ManualClock::new();
    let (rig, session) = a_host_to_set_up_on(
        timer,
        Clocks {
            continuous: Arc::new(clock.clone()),
            wall: WallClock::system(),
        },
    )
    .await;
    (rig, session, clock)
}

async fn a_host_to_set_up_on(
    timer: &Arc<HeldTimer>,
    clocks: Clocks,
) -> (Rig, kr_protocol::ids::SessionId) {
    let mut closed = None;
    let rig = Rig::start_on(
        Arrangement {
            enrolled: false,
            backup_on: false,
            ..Arrangement::NORMAL
        },
        Arc::clone(timer),
        clocks,
        |host| closed = Some(closed_session(host, b"a line\r\n", 9_000)),
    )
    .await;
    let session = closed.expect("a closed session");
    within(
        "the first status read",
        rig.served.web().requests_reach(STATUS, 1),
    )
    .await;
    (rig, session)
}

/// The owner's setup through the daemon, as the command makes it: the bundle is written to the
/// service first, the writer is enrolled by the host's owner key, managed backup storage is turned
/// on, and then the setup is recorded; the host then makes a backup that the recovery recipient the
/// kit's seed derives opens, with the producer and the writer the bundle names. A call made again
/// with the same bytes is answered from what the first left, and sends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_owners_setup_writes_the_bundle_then_enrols_the_writer_and_the_host_then_backs_up() {
    let timer = HeldTimer::held();
    let (rig, session) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());

    let before = rig.backup_status().await;
    assert_eq!(before.service.0.as_deref(), Some(rig.origin().as_str()));
    assert_eq!(before.sign_in, BackupSignIn::Usable);
    assert!(matches!(before.setup, BackupSetupState::None {}));
    let keys = before.keys.0.expect("the host's keys");
    assert_eq!(keys.writer_key_id, rig.writer.key_id());
    assert_eq!(keys.producer_key_id, daemon_producer(&rig.host).key_id());
    assert!(matches!(
        before.storage,
        BackupStorageState::Read {
            backup_on: false,
            ..
        }
    ));

    let made = rig.prepared_setup(archive_id(), false);
    let asked = web.arrived().len();
    let result = rig.enable(&made.params).await;
    assert_eq!(
        result,
        BackupEnableResult::Enabled {
            archive_id: archive_id(),
            kit_fingerprint: made.kit_fingerprint.clone(),
            enabled_at_ms: made.params.enabled_at_ms,
        }
    );

    // The order the specification gives: the bundle, then the writer, then storage on.
    let paths = rig.requested_since(asked);
    let at = |wanted: &str, skip: usize| {
        paths
            .iter()
            .enumerate()
            .filter(|(_, path)| path.as_str() == wanted)
            .nth(skip)
            .map(|(index, _)| index)
            .unwrap_or_else(|| panic!("no {wanted} in {paths:?}"))
    };
    assert!(at(SYNC, 0) < at(MANIFEST, 0), "{paths:?}");
    assert!(at(MANIFEST, 0) < at(RETENTION, 0), "{paths:?}");
    assert_eq!(
        web.bundle(&made.params.bundle_locator.to_string()),
        Some(made.params.sealed_bundle.as_slice().to_vec())
    );
    let sent = web.arrived();
    let signer = |path: &str| {
        sent[asked..]
            .iter()
            .find(|arrived| arrived.path == path)
            .and_then(|arrived| arrived.signed_by)
            .expect("a signed request")
    };
    let owner = kr_crypto::store::load_device_keys(
        open_store_in(&rig.host.environment().secrets_dir())
            .expect("the daemon's secret store")
            .store
            .as_ref(),
        &kr_controller::service::net::device_key_scope(rig.host.environment_id()),
    )
    .expect("the device keys read")
    .expect("the daemon made its device keys")
    .authorisation;
    let (kind, key) = signer(SYNC);
    assert_eq!(
        kind,
        kr_protocol::service::ServiceRequestSigner::Installation
    );
    assert_ne!(
        key,
        *rig.writer.public(),
        "the bundle is not signed with the writer"
    );
    assert_ne!(key, *owner.public(), "nor with the owner's key");
    assert_eq!(
        signer(MANIFEST),
        (
            kr_protocol::service::ServiceRequestSigner::Host,
            *owner.public()
        ),
        "the enrolment is the host's owner key's"
    );

    // Recorded, with the writer enrolled for the archive.
    let row = rig
        .controller
        .backup()
        .setup()
        .expect("a read")
        .expect("a setup");
    assert_eq!(row.record.archive_id, archive_id());
    assert_eq!(row.record.kit_fingerprint, made.kit_fingerprint);
    assert!(
        rig.controller
            .backup()
            .authorised_writers()
            .expect("a read")
            .contains(&(archive_id(), rig.writer.key_id()))
    );
    let after = rig.backup_status().await;
    // The status names the recipient the setup was made with, by its key and not only by the
    // fingerprint of it, so a caller can tell one recovery from another.
    assert!(matches!(
        after.setup,
        BackupSetupState::Committed { unusable, recovery_public_key, .. }
            if unusable.0.is_none() && recovery_public_key == made.params.recovery_public_key
    ));
    let (_, detail) = rig.production_check().await;
    assert!(detail.contains(&made.kit_fingerprint), "{detail}");

    // And the host backs up: the generation opens as the recovery recipient opens it.
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;
    let kit = kr_client::recovery::parse_kit(&made.kit).expect("the kit");
    let seed = kr_crypto::kdf::RecoverySeed::from_kit(&kit).expect("the seed");
    let recipient = seed.recipient().expect("the recipient");
    let members = opened_members_as(
        &rig,
        1,
        &kr_crypto::backup::ArchiveReader::Recovery(&recipient),
    );
    assert!(members.contains_key(&format!("sessions/{session}.json")));

    // Made again with the same bytes: answered from the record, with nothing sent. The carrier has
    // finished with the generation first, so that what it sends is not counted for the call.
    rig.carrier_passes(2).await;
    let asked = web.arrived().len();
    assert_eq!(rig.enable(&made.params).await, result);
    assert_eq!(
        web.arrived().len(),
        asked,
        "a repeat after success sends nothing"
    );
}

/// A bundle the service refuses is not followed by the writer's enrolment or a recorded setup, and
/// a call made again once the service takes it finishes the setup.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bundle_the_service_refuses_is_followed_by_no_enrolment_and_no_setup() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);

    web.refuse_bundle_writes(true);
    assert_eq!(
        rig.enable(&made.params).await,
        BackupEnableResult::Declined {
            cause: BackupEnableCause::NoAllowance {}
        }
    );
    assert_eq!(
        web.requests_to(MANIFEST),
        0,
        "no enrolment follows a refused bundle"
    );
    assert!(rig.controller.backup().setup().expect("a read").is_none());
    let (_, detail) = rig.production_check().await;
    assert!(
        detail.contains("the account has no backup allowance"),
        "{detail}"
    );
    let status = rig.backup_status().await;
    assert!(status.last_attempt.0.is_some());

    // The control: the same kit offered again once the service takes the bundle.
    web.refuse_bundle_writes(false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
    assert!(rig.backup_status().await.last_attempt.0.is_none());
    assert_eq!(rig.enrolments().len(), 1);
}

/// What `backup.status` keeps of the last call that did not set backups up follows the answers the
/// calls give: a decline keeps its cause, a call that ends as unknown replaces it with none, a call
/// that is refused leaves it as it was, and a call that sets backups up clears it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_last_attempt_follows_the_answers_and_is_left_as_it_was_by_a_call_that_is_refused() {
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    // A second kit for the archive, for the calls that follow the first one's decline: what is kept
    // names the kit of the last call that ended without setting backups up.
    let other = rig.prepared_setup(archive_id(), false);
    let attempt = |kit: &kr_client::recovery::PreparedSetup, cause| {
        Some(BackupLastAttempt {
            kit_fingerprint: kit.params.kit_fingerprint.clone(),
            cause,
        })
    };

    web.refuse_bundle_writes(true);
    assert_eq!(
        rig.enable(&made.params).await,
        BackupEnableResult::Declined {
            cause: BackupEnableCause::NoAllowance {}
        }
    );
    let declined = attempt(&made, Nullable::some(BackupEnableCause::NoAllowance {}));
    assert_eq!(rig.backup_status().await.last_attempt.0, declined);

    // A call the admission stops ends in no answer, so what was kept stays: the fence lands while
    // the bundle write is out.
    web.refuse_bundle_writes(false);
    web.fail(SYNC, 1, Moment::Slow);
    let sent = web.requests_to(SYNC);
    let call = rig.enable_outcome_in_the_background(&other.params);
    within("the bundle write", web.requests_reach(SYNC, sent + 1)).await;
    rig.controller.hold_fence(true);
    web.release_held();
    call.await
        .expect("the call ends")
        .expect_err("a call is refused while a fence is owed");
    rig.controller.hold_fence(false);
    assert_eq!(rig.backup_status().await.last_attempt.0, declined);

    // A call that ends as unknown replaces it, kit and cause: the second kit's, with no cause.
    web.fail(
        MANIFEST,
        1,
        Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: None,
        },
    );
    assert!(matches!(
        rig.enable(&other.params).await,
        BackupEnableResult::Unknown { retry_after_seconds } if retry_after_seconds.0.is_none()
    ));
    assert_eq!(
        rig.backup_status().await.last_attempt.0,
        attempt(&other, Nullable::null())
    );

    // A call that sets backups up clears it.
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
    assert_eq!(rig.backup_status().await.last_attempt.0, None);

    // So does a repeat answered from the record, after the second kit was declined for the archive.
    assert_eq!(
        rig.enable(&other.params).await,
        BackupEnableResult::Declined {
            cause: BackupEnableCause::AlreadySetUp {}
        }
    );
    assert_eq!(
        rig.backup_status().await.last_attempt.0,
        Some(BackupLastAttempt {
            kit_fingerprint: other.params.kit_fingerprint.clone(),
            cause: Nullable::some(BackupEnableCause::AlreadySetUp {}),
        })
    );
    // The enrolments are counted, and not the requests to the manifest route: the setup recorded
    // above wakes the carrier, which publishes the closed session's generation to that route.
    let (bundles, enrolments) = (web.requests_to(SYNC), rig.enrolments().len());
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
    assert_eq!(rig.backup_status().await.last_attempt.0, None);
    assert_eq!(
        (web.requests_to(SYNC), rig.enrolments().len()),
        (bundles, enrolments),
        "the repeat was answered from the record and wrote and enrolled nothing"
    );
}

/// A call goes on when the client that made it closes its connection: the daemon serves the call in
/// line and withdraws the connection's registration only after the call has ended. The bundle write
/// is held, the client's task dropped and the write let go, and the setup is recorded.
///
/// The case shows that the setup is recorded though the client's connection was closed while the
/// call was out. It does not order the daemon's reading of the end of that connection before the
/// release of the write: the daemon does nothing with the end of the stream while it serves the
/// call in line, so there is nothing to wait for. A door that stops the call at the end of the
/// stream fails the case when it reads that end before the call's last request, and the requests
/// that follow the release give it time to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_goes_on_when_the_client_that_made_it_closes_its_connection() {
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(SYNC, 1, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the bundle write", web.requests_reach(SYNC, 1)).await;
    call.abort();
    assert!(
        call.await
            .expect_err("the client's task is dropped")
            .is_cancelled()
    );
    // A look through another connection shows the call still running.
    assert!(matches!(
        rig.backup_status().await.setup,
        BackupSetupState::InProgress { .. }
    ));
    web.release_held();
    within("the call to end", async {
        while matches!(
            rig.backup_status().await.setup,
            BackupSetupState::InProgress { .. }
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(matches!(
        rig.backup_status().await.setup,
        BackupSetupState::Committed { .. }
    ));
    assert_eq!(rig.enrolments().len(), 1, "the writer was enrolled");
}

/// A write whose answer was lost is settled by reading the bundle: the same bytes are there, and
/// the call goes on in one try. A write that never reached the service is an unknown outcome the
/// repeat finishes, under the same request identity, and nothing is recorded in between.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bundle_write_whose_answer_was_lost_is_settled_by_the_bundle_and_one_that_never_left_is_made_again()
 {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());

    // Applied, and the answer lost.
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(SYNC, 1, Moment::After);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
    assert_eq!(
        web.requests_to(SYNC),
        2,
        "the write, and the read that found it applied"
    );

    // Never left: nothing at the service, an unknown outcome, nothing recorded.
    let (other, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(other.served.web());
    let made = other.prepared_setup(archive_id(), false);
    web.fail(SYNC, 1, Moment::Before);
    assert!(matches!(
        other.enable(&made.params).await,
        BackupEnableResult::Unknown { .. }
    ));
    assert!(other.controller.backup().setup().expect("a read").is_none());
    assert_eq!(web.requests_to(MANIFEST), 0);
    assert!(matches!(
        other.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
    let identities: Vec<String> = web
        .arrived()
        .iter()
        .filter(|arrived| arrived.path == SYNC)
        .filter_map(|arrived| {
            arrived.body["exchange"]["request_id"]
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(identities.len(), 2);
    assert_eq!(
        identities[0], identities[1],
        "the repeat carries the same identity"
    );
}

/// An enrolment whose answer was lost is an unknown outcome with nothing recorded, and the repeat
/// sends the same bytes: the service answers a different record at the same revision `FORBIDDEN`,
/// so a repeat that finishes is a repeat that sent the same bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_enrolment_whose_answer_was_lost_is_sent_again_with_the_same_bytes() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);

    web.fail(MANIFEST, 1, Moment::After);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Unknown { .. }
    ));
    assert!(rig.controller.backup().setup().expect("a read").is_none());
    // Not an instant later in the repeat: the same bytes are `unchanged`, a new instant is refused.
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
    let bodies: Vec<serde_json::Value> = rig
        .enrolments()
        .iter()
        .map(|enrol| enrol["record"]["payload"].clone())
        .collect();
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[0], bodies[1]);
}

/// Another archive is refused without `replace` and sends nothing; a call that is not the setup's
/// own keys is refused; the host's keys are named by `backup.status`.
///
/// The first call is followed by the host's first backup, which the carrier sends to the service
/// as soon as it is made. That backup is held where the producer has staged its first member until
/// the two refused calls have been answered, so that what reaches the service in between is what
/// those calls send.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_archive_is_refused_without_replace_and_a_call_naming_other_keys_is_refused() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    rig.production_looked(1).await;
    let first_backup = rig.controller.pause_the_next_pass_after_its_first_member();
    let first = rig.prepared_setup(archive_id(), false);
    assert!(matches!(
        rig.enable(&first.params).await,
        BackupEnableResult::Enabled { .. }
    ));
    within("the first backup is held", first_backup.reached()).await;

    let asked = rig.served.web().arrived().len();
    let second = rig.prepared_setup(archive_two(), false);
    assert_eq!(
        rig.enable(&second.params).await,
        BackupEnableResult::Declined {
            cause: BackupEnableCause::AlreadySetUp {}
        }
    );
    assert_eq!(
        rig.requested_since(asked),
        Vec::<String>::new(),
        "nothing was sent"
    );

    // Keys other than the ones the host holds.
    let mut wrong = rig.prepared_setup(archive_two(), true);
    wrong.params.writer_key_id = kr_crypto::keys::key_id(
        kr_protocol::pairing::KeyPurpose::Authorisation,
        AuthorisationKeyPair::generate()
            .expect("a key")
            .public()
            .as_bytes(),
    );
    assert_eq!(
        rig.enable(&wrong.params).await,
        BackupEnableResult::Declined {
            cause: BackupEnableCause::KeysChanged {}
        }
    );
    assert_eq!(
        rig.requested_since(asked),
        Vec::<String>::new(),
        "nothing was sent"
    );

    first_backup.resume();
    rig.until("the first backup is published", |rig| rig.published(1))
        .await;
}

/// `backup.status` and `kr doctor` tell a setup that is under way: while the call waits at the
/// service, while a repeat that had its turn after the first call failed is held at the enrolment
/// (the first call's entry is gone, the repeat's is not), and while the call is before its local
/// transaction. The control is the status when no call is running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_setup_under_way_is_told_by_status_and_the_doctor_at_each_point_of_the_call() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    assert!(matches!(
        rig.backup_status().await.setup,
        BackupSetupState::None {}
    ));

    // The first call is held at the service; a repeat waits behind it for the mutex.
    web.fail(SYNC, 1, Moment::Hold);
    let first = rig.enable_in_the_background(&made.params);
    within("the bundle write", web.requests_reach(SYNC, 1)).await;
    let second = rig.enable_in_the_background(&made.params);
    within("both calls are told", async {
        loop {
            if let BackupSetupState::InProgress { kit_fingerprints } =
                rig.backup_status().await.setup
                && kit_fingerprints.len() == 2
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    let (_, detail) = rig.production_check().await;
    assert!(
        detail.contains("a setup is in progress with the kit"),
        "{detail}"
    );

    // The first call fails; the repeat gets its turn and is held at the enrolment, so it is still
    // under way when the first call's entry is gone, and is told alone.
    web.fail(MANIFEST, 1, Moment::Slow);
    web.release_held();
    assert!(matches!(
        first.await.expect("the first call ends"),
        BackupEnableResult::Unknown { .. }
    ));
    within("the repeat's enrolment", web.requests_reach(MANIFEST, 1)).await;
    match rig.backup_status().await.setup {
        BackupSetupState::InProgress { kit_fingerprints } => assert_eq!(
            kit_fingerprints,
            vec![made.kit_fingerprint.clone()],
            "the repeat alone is told"
        ),
        other => panic!("the repeat is under way, and the status says {other:?}"),
    }
    let (_, detail) = rig.production_check().await;
    assert!(
        detail.contains("a setup is in progress with the kit"),
        "{detail}"
    );
    web.release_held();
    let finished = second.await.expect("the repeat ends");
    assert!(matches!(finished, BackupEnableResult::Enabled { .. }));
    assert!(matches!(
        rig.backup_status().await.setup,
        BackupSetupState::Committed { .. }
    ));

    // Held before its local transaction: the enrolment waits at the service.
    let (other, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(other.served.web());
    let made = other.prepared_setup(archive_id(), false);
    web.fail(MANIFEST, 1, Moment::Hold);
    let call = other.enable_in_the_background(&made.params);
    within("the enrolment", web.requests_reach(MANIFEST, 1)).await;
    assert!(matches!(
        other.backup_status().await.setup,
        BackupSetupState::InProgress { .. }
    ));
    assert!(other.controller.backup().setup().expect("a read").is_none());
    web.release_held();
    let _ = call.await.expect("the call ends");
}

/// A status read that has told the calls that are running does not then say that no setup is
/// recorded for a call that has recorded its setup and ended in between. The read is stopped between
/// its two reads, the call (held before its commit) commits and ends, and the read goes on: it
/// tells the call that was under way, or the setup it recorded, and never neither. A status that
/// read the recorded setup first would say that backups are not set up, and a person told that
/// discards a kit that is in use.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_status_read_never_misses_a_call_that_ends_between_its_two_reads() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let made = rig.prepared_setup(archive_id(), false);

    let (commit_reached, commit_go) = rig.controller.backup().pause_the_next_setup_commit();
    let call = rig.enable_in_the_background(&made.params);
    tokio::task::spawn_blocking(move || commit_reached.recv_timeout(Duration::from_secs(180)))
        .await
        .expect("the wait ends")
        .expect("the commit is on its thread");

    let (status_reached, status_go) = rig
        .controller
        .pause_the_next_status_between_its_reads()
        .expect("the host has a setup service");
    let status = rig.status_in_the_background();
    within("the status between its reads", status_reached.notified()).await;

    commit_go.send(()).expect("the commit is waiting");
    assert!(matches!(
        call.await.expect("the call ends"),
        BackupEnableResult::Enabled { .. }
    ));
    status_go.notify_one();
    let told = status.await.expect("the status ends");
    assert!(
        !matches!(told.setup, BackupSetupState::None {}),
        "the status says nothing is set up or under way for a call that recorded its setup: {:?}",
        told.setup
    );
    assert!(matches!(
        rig.backup_status().await.setup,
        BackupSetupState::Committed { .. }
    ));
}

/// A try that found an unreadable session readable is not counted until the generation that holds
/// it is made. The disk has too little room for it, so the pass stops after the try; the next look
/// the same day tries again, and says the same, where a try counted at once would say that nothing
/// has changed since the newest backup for a day.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_try_that_found_a_session_readable_is_made_again_when_the_pass_stops_after_it() {
    let timer = HeldTimer::held();
    let mut closed = None;
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        let session = closed_session(host, b"a session\r\n", 9_000);
        set_spool_mode(host, session, 0o000);
        closed = Some(session);
    })
    .await;
    let session = closed.expect("a closed session");
    let spool = rig.host.environment().session_spool(session);
    let readable = std::fs::read_dir(&spool)
        .expect("the spool")
        .flatten()
        .any(|entry| std::fs::File::open(entry.path()).is_ok());
    if readable {
        // A user that reads anywhere (root): the failure cannot be made.
        return;
    }
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.set_up();
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;

    // The spool is mended and the disk is short of room: a day on, the look finds the session
    // readable and stops for the room.
    set_spool_mode(&rig.host, session, 0o600);
    rig.controller
        .lower_producer_bounds(kr_controller::service::ProducerBounds {
            disk_reserve_bytes: u64::MAX / 2,
            ..kr_controller::service::ProducerBounds::PRODUCTION
        });
    timer.advance_day(Duration::from_secs(25 * 3600));
    for _ in 0..2 {
        rig.production_looked_afresh().await;
        rig.production_says("too little room").await;
    }
    assert_eq!(
        rig.controller.backup().generations().expect("a read").len(),
        1
    );

    // With room, the generation that holds the session is made.
    rig.controller
        .lower_producer_bounds(kr_controller::service::ProducerBounds::PRODUCTION);
    timer.run_by_itself();
    rig.controller.backup().signals().produce.notify_one();
    rig.until("the second generation is published", |rig| rig.published(2))
        .await;
}

/// A call that waits for another keeps the account it was admitted under. The host signs in as
/// another account while the call waits behind one that is held at the service: when its turn comes
/// no request of it leaves under the new account, and nothing is recorded. A call that took its
/// account when its turn came would write the bundle under the account that signed in meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_that_waits_for_another_keeps_the_account_it_was_admitted_under() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    web.issue_token("the-second-token", "account-two", &["backup.write"]);
    let made = rig.prepared_setup(archive_id(), false);

    web.fail(SYNC, 1, Moment::Hold);
    let first = rig.enable_in_the_background(&made.params);
    within("the bundle write", web.requests_reach(SYNC, 1)).await;
    let second = rig.enable_in_the_background(&made.params);
    within("both calls are told", async {
        loop {
            if let BackupSetupState::InProgress { kit_fingerprints } =
                rig.backup_status().await.setup
                && kit_fingerprints.len() == 2
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;

    rig.sign_in_with("account-two", "the-second-token").await;
    web.release_held();
    let another_account = BackupEnableResult::Declined {
        cause: BackupEnableCause::AnotherAccount {},
    };
    assert_eq!(first.await.expect("the first call ends"), another_account);
    assert_eq!(second.await.expect("the second call ends"), another_account);
    assert_eq!(
        web.requests_to(SYNC),
        1,
        "nothing of either call left under the account that signed in"
    );
    assert!(rig.controller.backup().setup().expect("a read").is_none());
    assert!(
        web.bundle(&made.params.bundle_locator.to_string())
            .is_none()
    );
}

/// A bundle write the service answers with a delay is not followed by the read that settles it
/// until the delay has passed: the call ends with the delay, and the service is asked nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delay_the_service_names_to_the_bundle_write_is_owed_to_the_read_that_settles_it() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(
        SYNC,
        1,
        Moment::Refuse {
            status: 429,
            code: "RATE_LIMITED",
            retry_after_seconds: Some(30),
        },
    );
    let result = rig.enable(&made.params).await;
    assert!(
        matches!(
            &result,
            BackupEnableResult::Unknown { retry_after_seconds }
                if retry_after_seconds.0.is_some()
        ),
        "{result:?}"
    );
    assert_eq!(
        web.requests_to(SYNC),
        1,
        "the read that settles the write waits for the delay"
    );
}

/// The causes of a bundle write the service refuses, each with its own answer and nothing recorded
/// or enrolled: a locator that holds another bundle, and a token the service does not take as an
/// account's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bundle_conflict_and_a_token_the_service_does_not_take_are_told_apart() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);

    web.put_bundle(
        &made.params.bundle_locator.to_string(),
        ACCOUNT,
        vec![1, 2, 3],
    );
    assert_eq!(
        rig.enable(&made.params).await,
        BackupEnableResult::Declined {
            cause: BackupEnableCause::BundleConflict {}
        }
    );

    let other = rig.prepared_setup(archive_two(), false);
    web.expire_token(TOKEN);
    assert_eq!(
        rig.enable(&other.params).await,
        BackupEnableResult::Declined {
            cause: BackupEnableCause::TokenNotAccepted {}
        }
    );
    assert_eq!(web.requests_to(MANIFEST), 0, "nothing was enrolled");
    assert!(rig.controller.backup().setup().expect("a read").is_none());
}

/// KR-REQ-24.16: a setup's commit that is still to be made keeps the daemon, and with it the
/// environment's lock, though the call that waited for it has stopped waiting. A commit that went on
/// after the lock was let go could record a setup beside the next daemon's start, which reads the
/// binding from the store as it stands then.
///
/// The commit is stopped on its thread before it commits, the call is aborted, and the test lets go
/// of every holder of the daemon it has. The environment stays held, at each of many looks, while
/// the commit waits; once the commit has ended it is let go. The daemon's own periodic tasks hold
/// the daemon for a moment each time they run, so a daemon the commit did not hold would be let go
/// at some of those looks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_setup_commit_still_to_be_made_keeps_the_environment_held() {
    use kr_controller::singleton::SingletonLock;

    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let made = rig.prepared_setup(archive_id(), false);
    let lock = rig.controller.paths().singleton_lock();
    let environment_id = rig.host.environment_id();

    let (arrived, go) = rig.controller.backup().pause_the_next_setup_commit();
    let call = tokio::spawn({
        let controller = Arc::clone(&rig.controller);
        let params = made.params.clone();
        async move { controller.enable_backups_for_a_test(params).await }
    });
    tokio::task::spawn_blocking(move || arrived.recv_timeout(Duration::from_secs(180)))
        .await
        .expect("the wait ends")
        .expect("the commit is on its thread");
    // The call stops waiting, and the test lets go of the daemon, keeping the tree it stands in.
    call.abort();
    assert!(call.await.expect_err("the call was ended").is_cancelled());
    let Rig {
        host,
        controller,
        serving,
        served,
        ..
    } = rig;
    for task in serving {
        task.abort();
        let _ = task.await;
    }
    drop(controller);

    for look in 0..300 {
        let taken = SingletonLock::hold(&lock, environment_id);
        assert!(
            matches!(
                taken,
                Err(kr_controller::ControllerError::AlreadyRunning { .. })
            ),
            "look {look}: the environment is held while the commit is still to be made: {:?}",
            taken.map(|_| ())
        );
        tokio::task::yield_now().await;
    }

    go.send(()).expect("the commit is waiting");
    within("the environment is let go", async {
        loop {
            match SingletonLock::hold(&lock, environment_id) {
                Ok(held) => break held,
                Err(_) => tokio::task::yield_now().await,
            }
        }
    })
    .await;
    // The lock goes before the tree it is in.
    drop(served);
    drop(host);
}

/// A host signed in as another account while a call runs commits nothing: the request that carries
/// a token is stopped before it leaves, and the enrolment, which carries none, is followed by a
/// comparison of the account before the setup is recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_as_another_account_during_the_call_stops_it_before_anything_is_recorded() {
    // During the bundle write, which the service has applied and not yet answered: the enrolment
    // goes out, which carries no token, and the request that follows it, which does, does not.
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(SYNC, 1, Moment::Slow);
    let call = rig.enable_in_the_background(&made.params);
    within("the bundle write", web.requests_reach(SYNC, 1)).await;
    rig.sign_in_as("account-2").await;
    web.release_held();
    assert_eq!(
        call.await.expect("the call ends"),
        BackupEnableResult::Declined {
            cause: BackupEnableCause::AnotherAccount {}
        }
    );
    assert_eq!(
        web.requests_to(MANIFEST),
        1,
        "the enrolment carries no token"
    );
    assert_eq!(
        web.requests_to(RETENTION),
        0,
        "no request that carries a token left under the account signed in since"
    );
    assert!(rig.controller.backup().setup().expect("a read").is_none());

    // During the last request, which the service has applied and not yet answered: every request
    // has left under the account the call began under, and the account is compared again before
    // anything is recorded.
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(RETENTION, 1, Moment::Slow);
    let call = rig.enable_in_the_background(&made.params);
    within("the retention change", web.requests_reach(RETENTION, 1)).await;
    rig.sign_in_as("account-2").await;
    web.release_held();
    assert_eq!(
        call.await.expect("the call ends"),
        BackupEnableResult::Declined {
            cause: BackupEnableCause::AnotherAccount {}
        }
    );
    assert!(rig.controller.backup().setup().expect("a read").is_none());
}

/// KR-REQ-09.09: a fence this host comes to owe while a setup call waits on the service stops the
/// setup being recorded. The call was admitted before the fence and its last request is what it
/// waits on, so the admission is asked again where the setup is recorded: the call is refused for
/// the fence and nothing is recorded, and the same call made again once the fence is let go finds
/// what the service holds and records the setup.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_owed_while_the_setup_waits_on_the_service_stops_the_record() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(RETENTION, 1, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the retention change", web.requests_reach(RETENTION, 1)).await;
    rig.controller.hold_fence(true);
    web.release_held();
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("the record is refused while a fence is owed");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(
        refusal.message.contains("fence"),
        "the refusal says why: {}",
        refusal.message
    );
    assert!(
        rig.controller.backup().setup().expect("a read").is_none(),
        "nothing was recorded"
    );

    // The control: with the fence let go, the same call is not refused and records the setup.
    rig.controller.hold_fence(false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
    assert!(rig.controller.backup().setup().expect("a read").is_some());
}

/// KR-REQ-09.09: a fence this host comes to owe while the setup waits on the service stops the
/// requests that follow as well as the record. The bundle write is the request the call waits on;
/// once the fence is owed neither the enrolment nor the retention change leaves, and nothing is
/// recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_owed_while_the_bundle_is_written_stops_the_requests_that_follow() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(SYNC, 1, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the bundle write", web.requests_reach(SYNC, 1)).await;
    rig.controller.hold_fence(true);
    web.release_held();
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("the setup is refused while a fence is owed");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert_eq!(web.requests_to(MANIFEST), 0, "the writer was not enrolled");
    assert_eq!(web.requests_to(RETENTION), 0, "retention was not changed");
    assert!(rig.controller.backup().setup().expect("a read").is_none());
}

/// KR-REQ-09.09: a fence this host comes to owe while the setup reads the storage state stops the
/// retention change that follows the read: it is the last request that changes the service, and the
/// read before it can last as long as the host bounds a request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_owed_while_the_storage_state_is_read_stops_the_retention_change() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(STATUS, 1, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within(
        "the read of the storage state",
        web.requests_reach(STATUS, 2),
    )
    .await;
    rig.controller.hold_fence(true);
    web.release_held();
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("the setup is refused while a fence is owed");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert_eq!(
        web.requests_to(MANIFEST),
        1,
        "the writer was enrolled before"
    );
    assert_eq!(web.requests_to(RETENTION), 0, "retention was not changed");
    assert!(rig.controller.backup().setup().expect("a read").is_none());
}

/// Waits until a request for the account's token waits at the gate a test raised.
async fn until_a_request_waits_for_its_token(rig: &Rig) {
    within("a request waiting for its token", async {
        while rig.controller.host_account().token_requests_waiting() == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

/// Waits until the carrier's first pass has ended. The carrier asks for the account token in that
/// pass, after the first read of the storage state, so a gate on the token raised before then can
/// be met by the carrier and not by the call a case is about.
async fn until_the_carriers_first_pass_has_ended(rig: &Rig) {
    let mut passes = rig.controller.backup_runtime().expect("a carrier").passes();
    within("the carrier's first pass", async {
        while *passes.borrow_and_update() < 1 {
            passes.changed().await.expect("the carrier is running");
        }
    })
    .await;
}

/// Raises the gate on the account token once the carrier has settled, with one request let through:
/// the call's check that a token can be had is that request, and the one after it is held.
async fn hold_the_request_after_the_first_for_its_token(
    rig: &Rig,
) -> kr_controller::account::TokenRequestsHeld {
    until_the_carriers_first_pass_has_ended(rig).await;
    rig.controller.host_account().hold_token_requests_after(1)
}

/// Waits until the request after the first is the one held at the gate, and not the first.
async fn until_the_request_after_the_first_waits_for_its_token(rig: &Rig) {
    until_a_request_waits_for_its_token(rig).await;
    assert_eq!(
        rig.controller.host_account().token_passes_left(),
        0,
        "the first request went through the gate"
    );
    assert_eq!(rig.controller.host_account().token_requests_waiting(), 1);
}

/// KR-REQ-09.09: a fence this host comes to owe while a request waits for the account token stops
/// that request. The retention change is the last request that changes the service, and it waits
/// for its token after the admission was last asked, so the admission is asked again once the token
/// is in hand: the change does not leave and nothing is recorded. The control: the same call, with
/// the fence let go, is not refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_owed_while_the_retention_change_waits_for_its_token_stops_it() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    until_the_carriers_first_pass_has_ended(&rig).await;
    web.fail(STATUS, 1, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within(
        "the read of the storage state",
        web.requests_reach(STATUS, 2),
    )
    .await;
    // From here a request for a token waits, as it does while the account is being changed.
    let tokens = rig.controller.host_account().hold_token_requests();
    web.release_held();
    until_a_request_waits_for_its_token(&rig).await;
    rig.controller.hold_fence(true);
    drop(tokens);
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("the change is refused while a fence is owed");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(
        refusal.message.contains("fence"),
        "the refusal says why: {}",
        refusal.message
    );
    assert_eq!(web.requests_to(RETENTION), 0, "retention was not changed");
    assert!(rig.controller.backup().setup().expect("a read").is_none());

    rig.controller.hold_fence(false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
    assert_eq!(web.requests_to(RETENTION), 1);
}

/// KR-REQ-09.09: a fence this host comes to owe while the call waits for its first token stops the
/// bundle write that follows. Nothing has left for the service yet, so the first request of a call
/// is held to the admission as much as the last.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_owed_while_the_call_waits_for_its_token_stops_the_bundle_write() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    until_the_carriers_first_pass_has_ended(&rig).await;
    // The gate holds only the requests made under an account fixed when a call began, which are the
    // call's: that the call's request waits here is what shows the gate selects them, so a gate
    // that holds nothing, or a call that asks at another token source, fails this case.
    let tokens = rig
        .controller
        .host_account()
        .hold_token_requests_fixed_to_an_account(0);
    let call = rig.enable_outcome_in_the_background(&made.params);
    until_a_request_waits_for_its_token(&rig).await;
    rig.controller.hold_fence(true);
    drop(tokens);
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("the bundle write is refused while a fence is owed");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(refusal.message.contains("fence"), "{}", refusal.message);
    assert_eq!(web.requests_to(SYNC), 0, "the bundle was not written");
    assert_eq!(web.requests_to(MANIFEST), 0, "the writer was not enrolled");
    assert!(rig.controller.backup().setup().expect("a read").is_none());
}

/// KR-REQ-09.09: a fence this host comes to owe while the bundle write waits for its own token
/// stops that write. The call's check that a token can be had goes through, so the request held is
/// the write's, and it is the admission asked once its token is in hand that stops it: no request
/// reaches the service. The control: with the fence let go, the same call writes the bundle.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_owed_while_the_bundle_write_waits_for_its_own_token_stops_it() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    let tokens = hold_the_request_after_the_first_for_its_token(&rig).await;
    let call = rig.enable_outcome_in_the_background(&made.params);
    until_the_request_after_the_first_waits_for_its_token(&rig).await;
    rig.controller.hold_fence(true);
    drop(tokens);
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("the bundle write is refused while a fence is owed");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(refusal.message.contains("fence"), "{}", refusal.message);
    assert_eq!(web.requests_to(SYNC), 0, "the bundle was not written");
    assert_eq!(web.requests_to(MANIFEST), 0, "the writer was not enrolled");
    assert!(rig.controller.backup().setup().expect("a read").is_none());

    rig.controller.hold_fence(false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
    assert_eq!(web.requests_to(SYNC), 1, "the control writes the bundle");
}

/// KR-REQ-09.09: a deadline that passes while the bundle write waits for its own token stops that
/// write: the deadline is asked once the token is in hand, as the fence is. The control: the same
/// call made again, with a deadline that stands, writes the bundle.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deadline_that_passes_while_the_bundle_write_waits_for_its_own_token_stops_it() {
    let (rig, _, clock) = a_host_to_set_up_on_a_clock(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    let tokens = hold_the_request_after_the_first_for_its_token(&rig).await;
    let call = rig.enable_outcome_in_the_background(&made.params);
    until_the_request_after_the_first_waits_for_its_token(&rig).await;
    clock.advance(Duration::from_millis(
        kr_protocol::limits::DEFAULT_MUTATION_TTL.get() + 1_000,
    ));
    drop(tokens);
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("a call whose deadline has passed is refused");
    assert!(refusal.message.contains("deadline"), "{}", refusal.message);
    assert_eq!(web.requests_to(SYNC), 0, "the bundle was not written");
    assert!(rig.controller.backup().setup().expect("a read").is_none());

    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
    assert_eq!(web.requests_to(SYNC), 1, "the control writes the bundle");
}

/// The service names `delay` to a look at its storage state that the owner makes with
/// `backup.status`, and the host owes it from then on. The case goes on from here only if it does.
///
/// A look bounds its wait for the sign-in and for the service in real time and, when a bound
/// passes, says nothing was read and owes nothing: a runner that stops for that long cuts the first
/// look and not the second. So the look is made again, with the fault armed before each one, until
/// the host owes a delay. A look that meets the fault and is not cut owes it, so this ends at the
/// first look that does. The guard is a failure guard of minutes, as [`within`] is: it only keeps
/// a case whose host never owes the delay from hanging, and decides nothing for a run that owes
/// it. The request the case holds beside the looks is bounded by the transport's read deadline, and
/// a stall longer than that ends it whatever this waits for.
///
/// A look that the service answered with the refusal and that left nothing owed lost the delay, and
/// the case fails there. The host counts the refusals it was given, so a look is told from one a
/// bound cut by what it was given and not by how long it took. A look the service refused tells
/// the owner that the read failed, and not that there was no token to read with. A look that says
/// it read is made again: the request of a look that was cut can take the fault late. The delay
/// owed is the one the service named.
async fn the_service_names_a_delay_to_a_look_at_its_storage_state(rig: &Rig, delay: Moment) {
    /// The longest the looks are made again for, as long as a wait on any other condition here.
    const LOOKS_GUARD: Duration = Duration::from_secs(180);

    let Moment::Refuse {
        retry_after_seconds: Some(named),
        ..
    } = delay
    else {
        panic!("a delay is named by a refusal that asks for one");
    };
    let quiet = rig.controller.backup_runtime().expect("a carrier").quiet();
    let mut said = None;
    let owed = tokio::time::timeout(LOOKS_GUARD, async {
        while quiet.left().is_none() {
            rig.served.web().fail(STATUS, 1, delay);
            let refused = rig.controller.backup_status_reads_refused();
            let storage = rig.backup_status().await.storage;
            let was_refused = rig.controller.backup_status_reads_refused() != refused;
            assert!(
                quiet.left().is_some() || !was_refused,
                "a look the service refused, naming {named} seconds, left nothing owed; it said \
                 {storage:?}"
            );
            if was_refused {
                assert_eq!(
                    storage,
                    BackupStorageState::Unread {
                        why: BackupStorageUnread::Failed
                    },
                    "a look the service refused, naming {named} seconds, said something else"
                );
            }
            said = Some(storage);
        }
    })
    .await;
    assert!(
        owed.is_ok(),
        "the looks at the storage state did not leave the delay the service named owed; the last \
         said {said:?}"
    );
    assert_eq!(
        quiet.left(),
        Some(Duration::from_secs(named)),
        "the delay the host owes is not the one the service named"
    );
}

/// KR-REQ-09.09: a call that waits for its first token while the service has asked to be left
/// alone, and meets a fence meanwhile, is refused for the fence and not told the delay. Nothing
/// leaves in either case; the answer is what differs. The control: with the fence let go, the same
/// call is told the delay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_owed_while_the_service_has_asked_to_be_left_alone_refuses_the_call_and_does_not_tell_the_delay()
 {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(
        SYNC,
        1,
        Moment::Refuse {
            status: 429,
            code: "RATE_LIMITED",
            retry_after_seconds: Some(30),
        },
    );
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Unknown { .. }
    ));
    until_the_carriers_first_pass_has_ended(&rig).await;
    let tokens = rig.controller.host_account().hold_token_requests();
    let call = rig.enable_outcome_in_the_background(&made.params);
    until_a_request_waits_for_its_token(&rig).await;
    rig.controller.hold_fence(true);
    drop(tokens);
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("a call is refused while a fence is owed, whatever else it meets");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(refusal.message.contains("fence"), "{}", refusal.message);
    assert_eq!(web.requests_to(SYNC), 1, "nothing left for the service");

    rig.controller.hold_fence(false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Unknown { retry_after_seconds } if retry_after_seconds.0.is_some()
    ));
    assert_eq!(
        web.requests_to(SYNC),
        1,
        "the delay kept the control call from sending its bundle"
    );
}

/// KR-REQ-09.09: a call that meets a fence while it waits on the service is refused for the fence
/// and not told a delay that was named meanwhile: before the read of the storage state that follows
/// the enrolment, before the read that settles a bundle write, and in the answer of that read, which
/// finds no bundle and tells the delay. Nothing more leaves in any case; the answer is what differs.
/// The control: with the fence let go, the same call is told the delay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_owed_while_the_call_waits_on_the_service_refuses_it_and_does_not_tell_a_delay_named_meanwhile()
 {
    let delay = Moment::Refuse {
        status: 429,
        code: "RATE_LIMITED",
        retry_after_seconds: Some(30),
    };

    // During the enrolment: the read of the storage state that follows it.
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(MANIFEST, 1, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the enrolment", web.requests_reach(MANIFEST, 1)).await;
    // The owner's look at the storage state meets the delay, which the host owes from then on.
    the_service_names_a_delay_to_a_look_at_its_storage_state(&rig, delay).await;
    rig.controller.hold_fence(true);
    web.release_held();
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("a call is refused while a fence is owed, whatever else it meets");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(refusal.message.contains("fence"), "{}", refusal.message);
    assert_eq!(web.requests_to(RETENTION), 0, "retention was not changed");
    assert!(rig.controller.backup().setup().expect("a read").is_none());

    rig.controller.hold_fence(false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Unknown { retry_after_seconds } if retry_after_seconds.0.is_some()
    ));

    // During the bundle write, which the service holds open and then lets go unanswered: the read
    // that settles it.
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(SYNC, 1, Moment::Hold);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the bundle write", web.requests_reach(SYNC, 1)).await;
    the_service_names_a_delay_to_a_look_at_its_storage_state(&rig, delay).await;
    rig.controller.hold_fence(true);
    web.release_held();
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("a call is refused while a fence is owed, whatever else it meets");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(refusal.message.contains("fence"), "{}", refusal.message);
    assert_eq!(web.requests_to(SYNC), 1, "the bundle was not read");
    assert_eq!(web.requests_to(MANIFEST), 0, "the writer was not enrolled");

    rig.controller.hold_fence(false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Unknown { retry_after_seconds } if retry_after_seconds.0.is_some()
    ));

    // During the read that settles the bundle write, which finds the bundle absent: its answer
    // tells the delay.
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(SYNC, 1, Moment::Hold);
    web.fail(SYNC, 2, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the bundle write", web.requests_reach(SYNC, 1)).await;
    web.release_held();
    within("the read that settles it", web.requests_reach(SYNC, 2)).await;
    the_service_names_a_delay_to_a_look_at_its_storage_state(&rig, delay).await;
    rig.controller.hold_fence(true);
    web.release_held();
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("a call is refused while a fence is owed, whatever else it meets");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(refusal.message.contains("fence"), "{}", refusal.message);
    assert_eq!(web.requests_to(MANIFEST), 0, "the writer was not enrolled");

    rig.controller.hold_fence(false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Unknown { retry_after_seconds } if retry_after_seconds.0.is_some()
    ));
}

/// Raises a fence and the gate on the account token while a request of the call is out, lets that
/// request go, and returns how the call ended. A call that asks for a token meanwhile waits at the
/// gate for good, so the wait for its end races the wait for a request at the gate, and a call that
/// does that fails the case at once and does not time out.
///
/// The gate holds only the requests made under an account fixed when a call began, and the next
/// `passing` of those go through. A look that a bound cut leaves a task that asks for the sign-in's
/// token later, and the carrier asks for tokens of its own; neither is held, and neither takes a
/// pass from the call.
async fn the_end_of_a_call_that_meets_a_fence_and_a_held_gate(
    rig: &Rig,
    call: tokio::task::JoinHandle<Result<BackupEnableResult, ProtocolError>>,
    passing: usize,
    release: impl FnOnce(),
) -> Result<BackupEnableResult, ProtocolError> {
    let gate = rig
        .controller
        .host_account()
        .hold_token_requests_fixed_to_an_account(passing);
    rig.controller.hold_fence(true);
    release();
    let ended = tokio::select! {
        ended = call => ended.expect("the call ends"),
        () = until_a_request_waits_for_its_token(rig) => {
            panic!("the call asked for a token while a fence is owed")
        }
    };
    assert_eq!(rig.controller.host_account().token_requests_waiting(), 0);
    drop(gate);
    ended
}

/// KR-REQ-09.09: a call that meets a fence while it waits on the service is refused before its
/// next request asks for a token, and not after: the token is not waited for, and nothing starts
/// that the call will not use. The gate on the account token is up when the held request goes, so a
/// call that asked for its token would wait there. The sites are the bundle write that follows
/// another call's turn, the read that settles a bundle write, the read of the storage state that
/// follows the enrolment, and the retention change that follows that read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_owed_while_the_call_waits_on_the_service_refuses_it_before_it_asks_for_a_token() {
    // The bundle write of a call that waited behind another: its check that a token can be had goes
    // through the one request let by, and the write is the next.
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    until_the_carriers_first_pass_has_ended(&rig).await;
    let web = Arc::clone(rig.served.web());
    let first = rig.prepared_setup(archive_id(), false);
    let second = rig.prepared_setup(archive_two(), false);
    web.fail(SYNC, 1, Moment::Slow);
    let earlier = rig.enable_outcome_in_the_background(&first.params);
    within("the first call's bundle write", web.requests_reach(SYNC, 1)).await;
    let later = rig.enable_outcome_in_the_background(&second.params);
    within("both calls are told", async {
        loop {
            if let BackupSetupState::InProgress { kit_fingerprints } =
                rig.backup_status().await.setup
                && kit_fingerprints.len() == 2
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    let refusal = the_end_of_a_call_that_meets_a_fence_and_a_held_gate(&rig, later, 1, || {
        web.release_held();
    })
    .await
    .expect_err("a call is refused while a fence is owed");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(refusal.message.contains("fence"), "{}", refusal.message);
    earlier
        .await
        .expect("the call ends")
        .expect_err("the first call is refused too");
    assert_eq!(web.requests_to(SYNC), 1, "only the first call wrote");

    // The read that settles a bundle write the service held and let go unanswered.
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    until_the_carriers_first_pass_has_ended(&rig).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(SYNC, 1, Moment::Hold);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the bundle write", web.requests_reach(SYNC, 1)).await;
    let refusal = the_end_of_a_call_that_meets_a_fence_and_a_held_gate(&rig, call, 0, || {
        web.release_held();
    })
    .await
    .expect_err("a call is refused while a fence is owed");
    assert!(refusal.message.contains("fence"), "{}", refusal.message);
    assert_eq!(web.requests_to(SYNC), 1, "the bundle was not read");

    // The read of the storage state that follows the enrolment.
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    until_the_carriers_first_pass_has_ended(&rig).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    let reads = web.requests_to(STATUS);
    web.fail(MANIFEST, 1, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the enrolment", web.requests_reach(MANIFEST, 1)).await;
    let refusal = the_end_of_a_call_that_meets_a_fence_and_a_held_gate(&rig, call, 0, || {
        web.release_held();
    })
    .await
    .expect_err("a call is refused while a fence is owed");
    assert!(refusal.message.contains("fence"), "{}", refusal.message);
    assert_eq!(
        web.requests_to(STATUS),
        reads,
        "the storage state was not read"
    );

    // The retention change that follows the read of the storage state.
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    until_the_carriers_first_pass_has_ended(&rig).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(STATUS, 1, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within(
        "the read of the storage state",
        web.requests_reach(STATUS, 2),
    )
    .await;
    let refusal = the_end_of_a_call_that_meets_a_fence_and_a_held_gate(&rig, call, 0, || {
        web.release_held();
    })
    .await
    .expect_err("a call is refused while a fence is owed");
    assert!(refusal.message.contains("fence"), "{}", refusal.message);
    assert_eq!(web.requests_to(RETENTION), 0, "retention was not changed");
}

/// KR-REQ-09.09: each request a setup makes for a token of the account is made under the account
/// the call fixed when it began. The fence cases above hold only such requests at the gate on the
/// account token, so a request made at another token source would pass the gate, and a call that
/// asked for a token while a fence is owed would not be seen to. With no fence owed, the gate lets
/// the next `passing` of the call's requests through and the one after waits: the first is the
/// check that a token can be had, and then come the bundle write, the read of the storage state and
/// the retention change, each waiting before the request that needs it leaves for the service. The
/// writer's enrolment carries no token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_request_a_setup_makes_for_a_token_is_one_the_gate_on_the_account_token_holds() {
    // What the service has been sent when the request after `passing` of them waits: the bundle
    // writes, the enrolments, the reads of the storage state since the carrier's first pass, and
    // the retention changes.
    let rungs = [
        (0, "the check that a token can be had", 0, 0, 0, 0),
        (1, "the bundle write", 0, 0, 0, 0),
        (2, "the read of the storage state", 1, 1, 0, 0),
        (3, "the retention change", 1, 1, 1, 0),
    ];
    for (passing, request, bundle, enrolments, reads_made, changes) in rungs {
        // The host's continuous clock stands still, so the call's deadline does not pass, whatever
        // the pace of the case while it holds the call.
        let (rig, _, _clock) = a_host_to_set_up_on_a_clock(&HeldTimer::held()).await;
        until_the_carriers_first_pass_has_ended(&rig).await;
        let web = Arc::clone(rig.served.web());
        let made = rig.prepared_setup(archive_id(), false);
        let reads = web.requests_to(STATUS);
        let gate = rig
            .controller
            .host_account()
            .hold_token_requests_fixed_to_an_account(passing);
        let mut call = rig.enable_outcome_in_the_background(&made.params);
        tokio::select! {
            ended = &mut call => panic!(
                "the call ended without asking for the token of {request} under its account: \
                 {ended:?}"
            ),
            () = until_a_request_waits_for_its_token(&rig) => {}
        }
        assert_eq!(rig.controller.host_account().token_requests_waiting(), 1);
        assert_eq!(
            rig.controller.host_account().token_passes_left(),
            0,
            "the requests before {request} went through the gate"
        );
        assert_eq!(
            web.requests_to(SYNC),
            bundle,
            "bundle writes sent before {request}"
        );
        assert_eq!(
            web.requests_to(MANIFEST),
            enrolments,
            "enrolments sent before {request}"
        );
        assert_eq!(
            web.requests_to(STATUS) - reads,
            reads_made,
            "reads of the storage state sent before {request}"
        );
        assert_eq!(
            web.requests_to(RETENTION),
            changes,
            "retention changes sent before {request}"
        );
        // The call is let go and ends, whatever it ends with: what it ends with depends on how long
        // the case held it (a request signed before the gate is refused as stale after five
        // minutes), and the rung is about the gate.
        drop(gate);
        let _ = call.await.expect("the call ends");
    }
}

/// KR-REQ-09.09: a deadline that passes while the call waits on the service refuses it and does not
/// tell a delay that was named meanwhile, as a fence does. The read that settles a bundle write
/// finds the bundle absent, and the answer would tell the delay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deadline_that_passes_while_the_call_waits_on_the_service_refuses_it_and_does_not_tell_a_delay_named_meanwhile()
 {
    let (rig, _, clock) = a_host_to_set_up_on_a_clock(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(SYNC, 1, Moment::Hold);
    web.fail(SYNC, 2, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the bundle write", web.requests_reach(SYNC, 1)).await;
    web.release_held();
    within("the read that settles it", web.requests_reach(SYNC, 2)).await;
    the_service_names_a_delay_to_a_look_at_its_storage_state(
        &rig,
        Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(5),
        },
    )
    .await;
    clock.advance(Duration::from_millis(
        kr_protocol::limits::DEFAULT_MUTATION_TTL.get() + 1_000,
    ));
    web.release_held();
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("a call whose deadline has passed is refused, whatever else it meets");
    assert!(refusal.message.contains("deadline"), "{}", refusal.message);
    assert_eq!(web.requests_to(MANIFEST), 0, "the writer was not enrolled");
}

/// KR-REQ-09.09: a call that ends with an answer that tells no delay, though a fence landed while
/// the read that settles its bundle write was out, is not shown that answer: it is told that what
/// became of the action is not shown, because the answer is a result of this request's own attempt
/// and the authority it stood on has gone. Only an answer that tells a delay is held to the
/// admission again inside the service, so the service ends the call as it found it and the door
/// withholds the result. In the first phase the read finds no bundle, because the write the service
/// held open acted on nothing; in the second it finds other bytes at the locator. The control: with
/// the fence let go, the same call records the setup.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_owed_while_the_read_that_settles_the_bundle_write_is_out_leaves_an_answer_that_tells_no_delay_as_it_is()
 {
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(SYNC, 1, Moment::Hold);
    web.fail(SYNC, 2, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the bundle write", web.requests_reach(SYNC, 1)).await;
    web.release_held();
    within("the read that settles it", web.requests_reach(SYNC, 2)).await;
    rig.controller.hold_fence(true);
    web.release_held();
    let told = call
        .await
        .expect("the call ends")
        .expect_err("a result is not shown while a fence is owed");
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");
    assert!(
        told.message.contains("may have been carried out"),
        "{}",
        told.message
    );
    assert_eq!(web.requests_to(MANIFEST), 0, "the writer was not enrolled");
    assert!(rig.controller.backup().setup().expect("a read").is_none());

    rig.controller.hold_fence(false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));

    // A decline is a result too, and is not shown: the locator holds other bytes, so the write is
    // refused and the read that settles it finds them.
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.put_bundle(
        &made.params.bundle_locator.to_string(),
        ACCOUNT,
        vec![1, 2, 3],
    );
    web.fail(SYNC, 2, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the read that settles it", web.requests_reach(SYNC, 2)).await;
    rig.controller.hold_fence(true);
    web.release_held();
    let told = call
        .await
        .expect("the call ends")
        .expect_err("a decline is not shown while a fence is owed");
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");
}

/// The seconds a call that ended as unknown was told to wait, when it was told some.
fn the_seconds_a_call_is_told(answer: &BackupEnableResult) -> Option<u64> {
    match answer {
        BackupEnableResult::Unknown {
            retry_after_seconds,
        } => retry_after_seconds.0.map(|seconds| seconds.get()),
        other => panic!("the call did not end as unknown: {other:?}"),
    }
}

/// What the host owes the service now.
fn the_delay_the_host_owes(rig: &Rig) -> Option<Duration> {
    rig.controller
        .backup_runtime()
        .expect("a carrier")
        .quiet()
        .left()
}

/// What the owner is told of the storage state by a look that finds the host signed in. A look
/// that finds the sign-in not renewed was cut by the bound it keeps on the wait for it, which a
/// runner that stops can pass, and says nothing of the service, so it is made again. Any other
/// state of the sign-in is a failure of the case.
async fn the_storage_state_the_owner_is_told(rig: &Rig) -> BackupStorageState {
    within("a look that finds the host signed in", async {
        loop {
            let status = rig.backup_status().await;
            match status.sign_in {
                BackupSignIn::Usable => return status.storage,
                BackupSignIn::NotRenewed => {}
                other => panic!("the look found the sign-in {other:?}"),
            }
        }
    })
    .await
}

/// KR-REQ-09.09: a delay the service names in an answer that ends the call before the place that
/// usually owes it is owed all the same, for as long as the service named, and holds back what asks
/// the service next. The owner's next look at the service is what shows it: it sends nothing and
/// says the service asked to be left alone. Three such answers. The first is the refusal of the
/// enrolment, which carries no token and so leaves under the account the call began under after
/// another account has signed in; the call ends as another account's. The second is the refusal of
/// the read that settles a bundle write, which carries the code of a token the service does not
/// take; the call ends as a decline for it. The third is the same read refused as unavailable; the
/// call ends as unknown with the delay, and the read is not sent again. The control for each: the
/// same answer naming no delay leaves the host owing none, so the delay owed is the service's and
/// not one the host adds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delay_named_in_an_answer_that_ends_the_call_at_once_is_owed() {
    let delayed = BackupStorageState::Unread {
        why: BackupStorageUnread::Delayed,
    };
    // Five seconds is less than the longest delay a client waits out by itself. A client sends a
    // request that is safe to repeat again after the delay of a 503 it is given, so at the sites that
    // refuse with a 503 a client that did not leave the delay to the caller would send the request
    // again and see no refusal. The 404 at the second site is not sent again by any client.
    for named in [Some(5_u64), None] {
        let refusal = |status: u16, code: &'static str| Moment::Refuse {
            status,
            code,
            retry_after_seconds: named,
        };
        let owed = named.map(Duration::from_secs);

        // The enrolment, after another account signed in while the bundle write was out. Its code
        // is not the rate limit's, so a delay owed for that one only does not pass.
        let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
        let web = Arc::clone(rig.served.web());
        let made = rig.prepared_setup(archive_id(), false);
        web.fail(SYNC, 1, Moment::Slow);
        web.fail(MANIFEST, 1, refusal(503, "SERVICE_UNAVAILABLE"));
        let call = rig.enable_in_the_background(&made.params);
        within("the bundle write", web.requests_reach(SYNC, 1)).await;
        rig.sign_in_as("account-2").await;
        web.release_held();
        assert_eq!(
            call.await.expect("the call ends"),
            BackupEnableResult::Declined {
                cause: BackupEnableCause::AnotherAccount {}
            }
        );
        assert_eq!(
            web.requests_to(MANIFEST),
            1,
            "the enrolment carries no token, so it left"
        );
        assert_eq!(the_delay_the_host_owes(&rig), owed);
        if named.is_some() {
            assert_eq!(the_storage_state_the_owner_is_told(&rig).await, delayed);
        }

        // The read that settles a bundle write the service held open and let go unanswered.
        let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
        let web = Arc::clone(rig.served.web());
        let made = rig.prepared_setup(archive_id(), false);
        web.fail(SYNC, 1, Moment::Hold);
        web.fail(SYNC, 2, refusal(404, "COLLECTION_ABSENT"));
        let call = rig.enable_in_the_background(&made.params);
        within("the bundle write", web.requests_reach(SYNC, 1)).await;
        web.release_held();
        assert_eq!(
            call.await.expect("the call ends"),
            BackupEnableResult::Declined {
                cause: BackupEnableCause::TokenNotAccepted {}
            }
        );
        assert_eq!(the_delay_the_host_owes(&rig), owed);
        if named.is_some() {
            assert_eq!(the_storage_state_the_owner_is_told(&rig).await, delayed);
        }

        // The same read, refused as unavailable. It is safe to repeat and the delay is short, so a
        // sync client that did not leave the delay to the caller would send it again.
        let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
        let web = Arc::clone(rig.served.web());
        let made = rig.prepared_setup(archive_id(), false);
        web.fail(SYNC, 1, Moment::Hold);
        web.fail(SYNC, 2, refusal(503, "SERVICE_UNAVAILABLE"));
        let call = rig.enable_in_the_background(&made.params);
        within("the bundle write", web.requests_reach(SYNC, 1)).await;
        web.release_held();
        let answer = call.await.expect("the call ends");
        assert_eq!(the_seconds_a_call_is_told(&answer), named);
        assert_eq!(web.requests_to(SYNC), 2, "the read was not sent again");
        assert_eq!(the_delay_the_host_owes(&rig), owed);
        if named.is_some() {
            assert_eq!(the_storage_state_the_owner_is_told(&rig).await, delayed);
        }
    }
}

/// KR-REQ-09.09: a delay the service names in the answer to a request that is out when a fence
/// lands stays owed, though the call is refused for the fence and is not told it. The enrolment is
/// held, the fence raised and the enrolment let go, and the service refuses it as unavailable for
/// 30 seconds. The control: with the fence let go, the same call is told the 30 seconds at its first
/// request, which does not leave.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delay_named_by_a_request_that_is_out_when_a_fence_lands_stays_owed_though_the_call_is_refused()
 {
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(
        MANIFEST,
        1,
        Moment::SlowRefuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(30),
        },
    );
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the enrolment", web.requests_reach(MANIFEST, 1)).await;
    assert_eq!(the_delay_the_host_owes(&rig), None);
    rig.controller.hold_fence(true);
    web.release_held();
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("a call is refused while a fence is owed, whatever else it meets");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(refusal.message.contains("fence"), "{}", refusal.message);
    assert_eq!(web.requests_to(RETENTION), 0, "retention was not changed");
    assert!(rig.controller.backup().setup().expect("a read").is_none());
    assert_eq!(
        the_delay_the_host_owes(&rig),
        Some(Duration::from_secs(30)),
        "the delay the refusal named was not owed"
    );

    rig.controller.hold_fence(false);
    let told = rig.enable(&made.params).await;
    assert_eq!(the_seconds_a_call_is_told(&told), Some(30));
    assert_eq!(
        web.requests_to(SYNC),
        1,
        "the delay kept the control call from writing its bundle again"
    );
    assert_eq!(
        web.requests_to(MANIFEST),
        1,
        "the delay kept the control call from enrolling again"
    );
}

/// KR-REQ-09.09: a delay the service named while the call waits on it holds back the request that
/// follows: the enrolment after the bundle write, the read of the storage state after the
/// enrolment, and the retention change after that read. The call ends as unknown with the delay and
/// the request does not leave. There is no fence in any of them, so it is the delay that decides.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delay_named_while_the_call_waits_on_the_service_holds_back_the_request_that_follows() {
    // Not the rate limit's code and not 30 seconds, which the other cases name: the delay owed is
    // the one the service named, whatever it was refused with.
    let delay = Moment::Refuse {
        status: 503,
        code: "SERVICE_UNAVAILABLE",
        retry_after_seconds: Some(45),
    };

    // During the bundle write: the enrolment.
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(SYNC, 1, Moment::Slow);
    let call = rig.enable_in_the_background(&made.params);
    within("the bundle write", web.requests_reach(SYNC, 1)).await;
    the_service_names_a_delay_to_a_look_at_its_storage_state(&rig, delay).await;
    web.release_held();
    assert_eq!(
        the_seconds_a_call_is_told(&call.await.expect("the call ends")),
        Some(45)
    );
    assert_eq!(web.requests_to(MANIFEST), 0, "the writer was not enrolled");

    // During the enrolment: the read of the storage state. The read asks for the account's token as
    // it begins, and the gate on the token is up when the enrolment goes, so a call that began it
    // would wait there. The gate holds only the requests made under an account fixed when a call
    // began. A look that a bound cut leaves a task that asks for the sign-in's token later, and the
    // carrier asks for tokens of its own; neither is held or counted. The read of the storage state
    // that a look makes is held, and it ends with the look, so once the helper has returned the
    // requests that wait are the call's. Requests to the status route are not counted: a look that
    // was cut can still reach the stand-in after the helper has returned.
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(MANIFEST, 1, Moment::Slow);
    let call = rig.enable_in_the_background(&made.params);
    within("the enrolment", web.requests_reach(MANIFEST, 1)).await;
    the_service_names_a_delay_to_a_look_at_its_storage_state(&rig, delay).await;
    let gate = rig
        .controller
        .host_account()
        .hold_token_requests_fixed_to_an_account(0);
    web.release_held();
    let ended = tokio::select! {
        ended = call => ended.expect("the call ends"),
        () = until_a_request_waits_for_its_token(&rig) => {
            panic!("the call began the read of the storage state while a delay is owed")
        }
    };
    assert_eq!(rig.controller.host_account().token_requests_waiting(), 0);
    drop(gate);
    assert_eq!(the_seconds_a_call_is_told(&ended), Some(45));

    // During the read of the storage state: the retention change.
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(STATUS, 1, Moment::Slow);
    let call = rig.enable_in_the_background(&made.params);
    within(
        "the read of the storage state",
        web.requests_reach(STATUS, 2),
    )
    .await;
    the_service_names_a_delay_to_a_look_at_its_storage_state(&rig, delay).await;
    web.release_held();
    assert_eq!(
        the_seconds_a_call_is_told(&call.await.expect("the call ends")),
        Some(45)
    );
    assert_eq!(web.requests_to(RETENTION), 0, "retention was not changed");
}

/// KR-REQ-09.09: a fence this host comes to owe while a call waits for another stops it before it
/// sends anything. The calls reach the service one at a time, so the second is admitted, waits
/// behind the first and has its turn after a fence it was not admitted under: its bundle is not
/// written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_owed_while_a_call_waits_for_another_stops_it_before_it_sends_anything() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let first = rig.prepared_setup(archive_id(), false);
    let second = rig.prepared_setup(archive_two(), false);
    web.fail(SYNC, 1, Moment::Slow);
    let earlier = rig.enable_outcome_in_the_background(&first.params);
    within("the first call's bundle write", web.requests_reach(SYNC, 1)).await;
    let later = rig.enable_outcome_in_the_background(&second.params);
    within("both calls are told", async {
        loop {
            if let BackupSetupState::InProgress { kit_fingerprints } =
                rig.backup_status().await.setup
                && kit_fingerprints.len() == 2
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    rig.controller.hold_fence(true);
    web.release_held();
    for call in [earlier, later] {
        let refusal = call
            .await
            .expect("the call ends")
            .expect_err("a call is refused while a fence is owed");
        assert_eq!(refusal.code, ErrorCode::PermissionDenied);
        assert!(refusal.message.contains("fence"), "{}", refusal.message);
    }
    assert_eq!(
        web.requests_to(SYNC),
        1,
        "only the first call wrote its bundle"
    );
    assert_eq!(web.requests_to(MANIFEST), 0, "no writer was enrolled");
    assert!(rig.controller.backup().setup().expect("a read").is_none());
}

/// KR-REQ-09.09: a deadline that passes while the call waits on the service stops the request that
/// follows and the record. The deadline is the one the call was admitted under, on the clock the
/// daemon decides it on, and the requests of a slow service are what it runs out in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deadline_that_passes_while_the_call_waits_on_the_service_stops_what_follows() {
    // During the bundle write: the enrolment does not leave.
    let (rig, _, clock) = a_host_to_set_up_on_a_clock(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(SYNC, 1, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the bundle write", web.requests_reach(SYNC, 1)).await;
    clock.advance(Duration::from_millis(
        kr_protocol::limits::DEFAULT_MUTATION_TTL.get() + 1_000,
    ));
    web.release_held();
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("a call whose deadline has passed is refused");
    assert!(refusal.message.contains("deadline"), "{}", refusal.message);
    assert_eq!(web.requests_to(MANIFEST), 0, "the writer was not enrolled");
    assert!(rig.controller.backup().setup().expect("a read").is_none());

    // During the last request: the setup is not recorded.
    let (rig, _, clock) = a_host_to_set_up_on_a_clock(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(RETENTION, 1, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the retention change", web.requests_reach(RETENTION, 1)).await;
    clock.advance(Duration::from_millis(
        kr_protocol::limits::DEFAULT_MUTATION_TTL.get() + 1_000,
    ));
    web.release_held();
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("a call whose deadline has passed is refused");
    assert!(refusal.message.contains("deadline"), "{}", refusal.message);
    assert!(
        rig.controller.backup().setup().expect("a read").is_none(),
        "nothing was recorded"
    );

    // The control: the same call made again, with a deadline that stands, records the setup.
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
}

/// KR-REQ-09.09: a registration withdrawn while the call waits on the service stops the request
/// that follows and the record. The authority the call was admitted under is the host's, and it is
/// withdrawn as the host withdraws it, which takes the connection's registration with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_registration_withdrawn_while_the_call_waits_on_the_service_stops_what_follows() {
    // During the bundle write: the enrolment does not leave.
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(SYNC, 1, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the bundle write", web.requests_reach(SYNC, 1)).await;
    rig.controller
        .revoke_authority()
        .await
        .expect("the authority is withdrawn");
    web.release_held();
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("a call whose registration is gone is refused");
    assert!(refusal.message.contains("withdrawn"), "{}", refusal.message);
    assert_eq!(web.requests_to(MANIFEST), 0, "the writer was not enrolled");
    assert!(rig.controller.backup().setup().expect("a read").is_none());

    // During the last request: the setup is not recorded.
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    web.fail(RETENTION, 1, Moment::Slow);
    let call = rig.enable_outcome_in_the_background(&made.params);
    within("the retention change", web.requests_reach(RETENTION, 1)).await;
    rig.controller
        .revoke_authority()
        .await
        .expect("the authority is withdrawn");
    web.release_held();
    let refusal = call
        .await
        .expect("the call ends")
        .expect_err("a call whose registration is gone is refused");
    assert!(refusal.message.contains("withdrawn"), "{}", refusal.message);
    assert!(
        rig.controller.backup().setup().expect("a read").is_none(),
        "nothing was recorded"
    );

    // The control: the same call on a connection of the authority now in force records the setup.
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
}

/// KR-REQ-09.09: a repeat of a call that finished is answered from the setup it recorded, to a
/// caller whose registration stands. A fence this host comes to owe after the repeat was admitted
/// and before it is answered stops the answer, as it stops a call that has something to do. The
/// repeat waits behind a call of another kit, which the fence ends; the control is the same repeat
/// made again with the fence let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_answered_from_the_recorded_setup_is_refused_when_a_fence_lands_before_it_is_answered()
 {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));

    // A replacement holds the service's turn at its bundle write; the repeat is admitted behind it.
    let replacement = rig.prepared_setup(archive_two(), true);
    web.fail(SYNC, 1, Moment::Slow);
    let holding = rig.enable_outcome_in_the_background(&replacement.params);
    within(
        "the replacement's bundle write",
        web.requests_reach(SYNC, 2),
    )
    .await;
    let repeat = rig.enable_outcome_in_the_background(&made.params);
    within("both calls are told", async {
        loop {
            if let BackupSetupState::InProgress { kit_fingerprints } =
                rig.backup_status().await.setup
                && kit_fingerprints.len() == 2
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    rig.controller.hold_fence(true);
    web.release_held();
    let held = holding
        .await
        .expect("the call ends")
        .expect_err("a call that has something to do is refused while a fence is owed");
    let repeated = repeat
        .await
        .expect("the call ends")
        .expect_err("a repeat is not answered while a fence is owed");
    assert_eq!(
        held.code,
        ErrorCode::PermissionDenied,
        "{held:?} {repeated:?}"
    );
    assert!(held.message.contains("fence"), "{}", held.message);
    // The repeat would be answered from the setup the first call recorded, which is a copy: the
    // door does not show it once the fence is owed, and says that what became of the action is not
    // shown, not that the host refused.
    assert_eq!(
        repeated.code,
        ErrorCode::OutcomeUnknown,
        "{held:?} {repeated:?}"
    );
    assert!(
        repeated.message.contains("may have been carried out"),
        "{}",
        repeated.message
    );

    rig.controller.hold_fence(false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
}

/// KR-REQ-09.09: a repeat of a call that finished is answered from the setup it recorded only to a
/// caller whose registration stands. The authority this host withdraws after the repeat was admitted
/// and before it is answered takes the registration with it and leaves no fence owed, so what stops
/// the answer is the registration and not the fence. The repeat waits behind a call of another kit,
/// which the withdrawal ends; the control is the same repeat made again on a connection of the
/// authority now in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_answered_from_the_recorded_setup_is_refused_when_its_registration_is_withdrawn_before_it_is_answered()
 {
    let (rig, _) = a_host_to_set_up(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));

    // A replacement holds the service's turn at its bundle write; the repeat is admitted behind it.
    let replacement = rig.prepared_setup(archive_two(), true);
    web.fail(SYNC, 1, Moment::Slow);
    let holding = rig.enable_outcome_in_the_background(&replacement.params);
    within(
        "the replacement's bundle write",
        web.requests_reach(SYNC, 2),
    )
    .await;
    let repeat = rig.enable_outcome_in_the_background(&made.params);
    within("both calls are told", async {
        loop {
            if let BackupSetupState::InProgress { kit_fingerprints } =
                rig.backup_status().await.setup
                && kit_fingerprints.len() == 2
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    rig.controller
        .revoke_authority()
        .await
        .expect("the authority is withdrawn");
    web.release_held();
    let held = holding
        .await
        .expect("the call ends")
        .expect_err("a call whose registration is gone is refused");
    let repeated = repeat
        .await
        .expect("the call ends")
        .expect_err("a repeat whose registration is gone is not answered");
    assert_eq!(
        held.code,
        ErrorCode::PermissionDenied,
        "{held:?} {repeated:?}"
    );
    assert!(held.message.contains("withdrawn"), "{}", held.message);
    // The repeat would be answered from the recorded setup, which is a copy: it is not shown to a
    // connection whose registration is gone.
    assert_eq!(
        repeated.code,
        ErrorCode::OutcomeUnknown,
        "{held:?} {repeated:?}"
    );
    assert!(
        repeated.message.contains("may have been carried out"),
        "{}",
        repeated.message
    );

    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
}

/// KR-REQ-09.09: the refusal that a setup already stands for another archive is read from the setup
/// the host recorded, so it is a copy: told to a caller whose registration stands with no fence
/// owed, and not shown to one whose request meets a fence before it is answered, who is told that
/// what became of the action is not shown. The call waits behind a replacement that the fence ends;
/// the control is the same call made again with the fence let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_refusal_that_a_setup_already_stands_is_not_shown_when_a_fence_lands_before_it_is_answered()
 {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));

    // A replacement holds the service's turn at its bundle write; the declined call waits behind it.
    let replacement = rig.prepared_setup(archive_two(), true);
    let another = rig.prepared_setup(archive_two(), false);
    web.fail(SYNC, 1, Moment::Slow);
    let holding = rig.enable_outcome_in_the_background(&replacement.params);
    within(
        "the replacement's bundle write",
        web.requests_reach(SYNC, 2),
    )
    .await;
    let declined = rig.enable_outcome_in_the_background(&another.params);
    within("both calls are told", async {
        loop {
            if let BackupSetupState::InProgress { kit_fingerprints } =
                rig.backup_status().await.setup
                && kit_fingerprints.len() == 2
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    rig.controller.hold_fence(true);
    web.release_held();
    let held = holding
        .await
        .expect("the call ends")
        .expect_err("a call that has something to do is refused while a fence is owed");
    let told = declined
        .await
        .expect("the call ends")
        .expect_err("a refusal read from the setup is not shown while a fence is owed");
    assert_eq!(held.code, ErrorCode::PermissionDenied, "{held:?} {told:?}");
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{held:?} {told:?}");
    assert!(
        told.message.contains("may have been carried out"),
        "{}",
        told.message
    );

    rig.controller.hold_fence(false);
    assert_eq!(
        rig.enable(&another.params).await,
        BackupEnableResult::Declined {
            cause: BackupEnableCause::AlreadySetUp {}
        }
    );
}

/// KR-REQ-09.09: a repeat of a call that finished is answered from the setup it recorded when its
/// deadline has passed, as a receipt outlives the deadline it was accepted under. The repeat waits
/// behind a call of another kit, and the deadline passes while it waits: the other call is refused
/// for it, and the repeat is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_answered_from_the_recorded_setup_is_answered_when_its_deadline_has_passed() {
    let (rig, _, clock) = a_host_to_set_up_on_a_clock(&HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let made = rig.prepared_setup(archive_id(), false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));

    let replacement = rig.prepared_setup(archive_two(), true);
    web.fail(SYNC, 1, Moment::Slow);
    let holding = rig.enable_outcome_in_the_background(&replacement.params);
    within(
        "the replacement's bundle write",
        web.requests_reach(SYNC, 2),
    )
    .await;
    let repeat = rig.enable_outcome_in_the_background(&made.params);
    within("both calls are told", async {
        loop {
            if let BackupSetupState::InProgress { kit_fingerprints } =
                rig.backup_status().await.setup
                && kit_fingerprints.len() == 2
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    clock.advance(Duration::from_millis(
        kr_protocol::limits::DEFAULT_MUTATION_TTL.get() + 1_000,
    ));
    web.release_held();
    let refusal = holding
        .await
        .expect("the call ends")
        .expect_err("a call that has something to do is refused for its deadline");
    assert!(refusal.message.contains("deadline"), "{}", refusal.message);
    assert!(
        matches!(
            repeat.await.expect("the call ends"),
            Ok(BackupEnableResult::Enabled { .. })
        ),
        "the repeat is answered from what the first call recorded"
    );
}

/// `backup.status` says why a setup that is recorded cannot make backups: the account signed in is
/// not the one it belongs to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_status_of_a_setup_says_when_another_account_is_signed_in() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let made = rig.prepared_setup(archive_id(), false);
    assert!(matches!(
        rig.enable(&made.params).await,
        BackupEnableResult::Enabled { .. }
    ));
    rig.sign_in_as("account-2").await;
    assert!(matches!(
        rig.backup_status().await.setup,
        BackupSetupState::Committed { unusable, .. }
            if unusable.0 == Some(BackupUnusable::Account)
    ));
}

/// A replacement commits the setup of another archive, retires the earlier archive's writer and
/// takes back what the earlier archive had not finished; the earlier archive's published
/// generations and objects stay at the service. A replacement that fails before it commits leaves
/// all of it as it was, and the carrier still bound to the earlier account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replacement_retires_the_earlier_writer_and_takes_back_its_unfinished_work_and_a_failed_one_changes_nothing()
 {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let first = rig.prepared_setup(archive_id(), false);
    assert!(matches!(
        rig.enable(&first.params).await,
        BackupEnableResult::Enabled { .. }
    ));
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;

    // Work of the earlier archive that has not left: its upload waits at the service.
    let sent_before = web.requests_to(PART) + web.requests_to(COMPLETE);
    web.fail(CREATE, 1, Moment::Hold);
    let creates = web.requests_to(CREATE);
    rig.admit_to_an_enrolled_archive(2, &[(2, plaintext(2048))]);
    within("the upload begins", web.requests_reach(CREATE, creates + 1)).await;
    let epoch = rig.controller.backup().binding().read().epoch;

    // A replacement the service refuses changes nothing.
    let second = rig.prepared_setup(archive_two(), true);
    web.refuse_bundle_writes(true);
    assert!(matches!(
        rig.enable(&second.params).await,
        BackupEnableResult::Declined { .. }
    ));
    web.refuse_bundle_writes(false);
    assert_eq!(rig.controller.backup().binding().read().epoch, epoch);
    assert_eq!(
        rig.controller
            .backup()
            .setup()
            .expect("a read")
            .expect("a setup")
            .record
            .archive_id,
        archive_id()
    );
    assert_eq!(
        rig.controller
            .backup()
            .generation(archive_id(), BackupGeneration::new(2))
            .expect("a read")
            .expect("the generation")
            .production,
        Production::Producing
    );

    // The replacement that goes through.
    let result = rig.enable(&second.params).await;
    assert!(
        matches!(result, BackupEnableResult::Enabled { .. }),
        "{result:?}"
    );
    assert!(rig.controller.backup().binding().read().epoch > epoch);
    assert_eq!(
        rig.controller
            .backup()
            .setup()
            .expect("a read")
            .expect("a setup")
            .record
            .archive_id,
        archive_two()
    );
    let writers = rig
        .controller
        .backup()
        .authorised_writers()
        .expect("a read");
    assert!(writers.contains(&(archive_two(), rig.writer.key_id())));
    assert!(
        !writers.contains(&(archive_id(), rig.writer.key_id())),
        "the earlier archive's writer is retired"
    );
    assert_eq!(
        rig.controller
            .backup()
            .generation(archive_id(), BackupGeneration::new(2))
            .expect("a read")
            .expect("the generation")
            .production,
        Production::Cancelled,
        "what the earlier archive had not finished is taken back"
    );
    // What was published stays published, and its objects stay at the service.
    assert!(rig.published(1));
    web.release_held();
    timer.run_by_itself();
    // The replacement is followed by the new archive's first backup. Once it is published, and the
    // carrier has looked again, what the service was sent in parts and completions is those of the
    // earlier archive's first generation and of the new archive's, and none of the earlier
    // archive's second generation.
    rig.until("the new archive's first backup is published", |rig| {
        rig.published_of(archive_two()) > 0
    })
    .await;
    rig.carrier_passes(2).await;
    // Each object is sent in as many parts as its ciphertext fills, and completed once.
    let sent_for_the_new_archive: usize = rig
        .controller
        .backup()
        .generations()
        .expect("a read")
        .iter()
        .filter(|generation| generation.archive_id == archive_two())
        .flat_map(|generation| {
            rig.controller
                .backup()
                .objects(generation.archive_id, generation.backup_generation)
                .expect("a read")
        })
        .map(|object| {
            usize::try_from(object.encrypted_len.div_ceil(STORAGE_PART_SIZE_BYTES))
                .expect("a count of parts")
                + 1
        })
        .sum();
    assert!(
        sent_for_the_new_archive > 0,
        "the new archive's backup has objects"
    );
    assert_eq!(
        web.requests_to(PART) + web.requests_to(COMPLETE),
        sent_before + sent_for_the_new_archive,
        "the new archive's objects were sent once each, and nothing of the earlier archive's \
         second generation was"
    );
}

/// A replacement under another account sends no request for the earlier archive, and records no
/// deletion of its objects as done: the service answers "not found" to the other account for an
/// object the first account paid for, and a deletion recorded then would be one that never
/// happened. The account's recorded snapshots are lower than the generations the earlier archive
/// holds, which is when a host that kept deleting would delete.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replacement_under_another_account_sends_nothing_for_the_earlier_archive() {
    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    web.issue_token("the-second-token", "account-two", &["backup.write"]);
    let first = rig.prepared_setup(archive_id(), false);
    assert!(matches!(
        rig.enable(&first.params).await,
        BackupEnableResult::Enabled { .. }
    ));
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;
    rig.admit_to_an_enrolled_archive(2, &[(2, plaintext(2048))]);
    rig.until("the second generation is published", |rig| rig.published(2))
        .await;
    rig.admit_to_an_enrolled_archive(3, &[(3, plaintext(2048))]);
    rig.until("the third generation is published", |rig| rig.published(3))
        .await;

    // The new archive's first generation is the test's, sealed below. The replacement wakes the
    // daemon's own producer, and a producer with content to pack would admit that same generation
    // first: it has nothing it may pack, so there is no order to win.
    rig.controller
        .lower_producer_bounds(kr_controller::service::ProducerBounds {
            configuration_member_bytes: 0,
            members: 0,
            ..kr_controller::service::ProducerBounds::PRODUCTION
        });
    // Another account signs in and replaces the setup; its snapshots would delete the oldest.
    rig.sign_in_with("account-two", "the-second-token").await;
    let second = rig.prepared_setup(archive_two(), true);
    let result = rig.enable(&second.params).await;
    assert!(
        matches!(result, BackupEnableResult::Enabled { .. }),
        "{result:?}"
    );
    let asked = web.arrived().len();
    web.set_daily_snapshots(2);
    timer.run_by_itself();
    // The new archive has a generation of its own to upload, which is when the carrier reads what
    // the account records, and so the pass in which a host that kept deleting would delete the
    // earlier archive's oldest generations.
    seal_and_admit(
        &rig.controller,
        &rig.writer,
        (&rig.sender, &rig.device),
        archive_two(),
        1,
        &[(4, plaintext(2048))],
        false,
    );
    rig.until("the new archive's generation is published", |rig| {
        rig.controller
            .backup()
            .generation(archive_two(), BackupGeneration::new(1))
            .expect("the store reads")
            .is_some_and(|record| {
                record.production == Production::Complete && record.remote == Remote::Published
            })
    })
    .await;
    rig.carrier_passes(2).await;
    let since = rig.requested_since(asked);
    assert!(
        since.iter().any(|path| path == STATUS),
        "the pass asked the service what the account records: {since:?}"
    );
    assert!(
        since.iter().all(|path| path != DELETE),
        "no deletion left for the earlier archive: {since:?}"
    );
    for generation in 1..=3 {
        assert!(
            rig.controller
                .backup()
                .objects(archive_id(), BackupGeneration::new(generation))
                .expect("a read")
                .iter()
                .all(|object| object.released_at_ms.is_none()),
            "no deletion of generation {generation} is recorded as done"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// The host's backups under another computer's own recovery.
// ---------------------------------------------------------------------------------------------

/// A computer of the owner's that keeps a recovery seed, and a bundle of its own at the service, as
/// the companion does.
struct Computer {
    seed: kr_crypto::kdf::RecoverySeed,
    context: kr_protocol::archive::RecoveryContext,
    bundles: kr_client::recovery::BundleStore,
    _records: tempfile::TempDir,
}

impl Computer {
    /// Recovery turned on at the service the rig's host uses: a seed, and the first bundle.
    async fn with_recovery_on(rig: &Rig) -> Self {
        let seed = kr_crypto::kdf::RecoverySeed::generate().expect("a seed");
        let context = kr_protocol::archive::RecoveryContext {
            service_origin: rig.origin(),
            bundle_locator: kr_client::recovery::fresh_locator().expect("a locator"),
        };
        let records = tempfile::tempdir().expect("a directory for the store's record");
        let origin = GatewayOrigin::new(rig.served.origin()).expect("the service's origin");
        let http = HttpService::with(
            origin.clone(),
            kr_client::services::HttpDeadlines::default(),
            managed_response_limits(),
        )
        .expect("a transport");
        let service = kr_client::services::ManagedSyncService::new(
            origin,
            Arc::new(http),
            Arc::new(Owner {
                key: AuthorisationKeyPair::generate().expect("a key"),
            }),
        )
        .presenting(
            Arc::new(Bearer(TOKEN.to_owned())),
            kr_client::services::account::BACKUP_WRITE_SCOPE,
        );
        let mut bundles = kr_client::recovery::BundleStore::open(
            Arc::new(service),
            context.clone(),
            records.path(),
        )
        .expect("a bundle store");
        let now = kr_ipc::now_ms();
        bundles
            .commit(
                &seed,
                &mut kr_client::recovery::BundleStore::empty(now),
                now,
            )
            .await
            .expect("the first bundle");
        Self {
            seed,
            context,
            bundles,
            _records: records,
        }
    }

    /// The fingerprint of this computer's kit.
    fn fingerprint(&self) -> String {
        kr_client::recovery::kit_fingerprint(self.seed.recipient().expect("a recipient").public())
    }

    /// The bundle at the service, opened with this computer's kit and nothing else.
    fn bundle_at(&self, rig: &Rig) -> kr_protocol::archive::RecoveryBundle {
        let sealed = rig
            .served
            .web()
            .bundle(&self.context.bundle_locator)
            .expect("the service holds the bundle");
        let key = self.seed.bundle_key_for(&self.context).expect("a key");
        kr_crypto::archive::decrypt_recovery_bundle(&key, &sealed)
            .expect("the kit opens the bundle")
    }

    /// What `generation` of `archive` holds, opened as a restore holding only this computer's kit
    /// opens it: the writer and the producer are those the bundle names, and the key is the kit's.
    fn opens(
        &self,
        rig: &Rig,
        archive: ArchiveId,
        generation: u64,
    ) -> std::collections::BTreeMap<String, Vec<u8>> {
        use kr_crypto::backup::{ArchiveExpectation, ArchiveReader, GenerationExpectation};

        let bundle = self.bundle_at(rig);
        assert!(
            bundle
                .collections
                .iter()
                .any(|collection| collection.archive_id == archive),
            "the bundle names the archive"
        );
        let writers: Vec<TrustedWriter> = bundle.trusted_writers.iter().cloned().collect();
        let producer = bundle
            .trusted_producers
            .iter()
            .next()
            .expect("the bundle names the host's producer")
            .stored_envelope_key;
        let recipient = self.seed.recipient().expect("a recipient");
        let reader = ArchiveReader::Recovery(&recipient);
        let record = rig
            .controller
            .backup()
            .generation(archive, BackupGeneration::new(generation))
            .expect("a read")
            .expect("the generation");
        let descriptor_bytes = record.descriptor.expect("a descriptor");
        let descriptor =
            kr_protocol::archive::ArchiveDescriptor::from_canonical_bytes(&descriptor_bytes)
                .expect("a descriptor");
        let web = rig.served.web();
        let stored = |object: BackupObjectId| {
            web.stored(&archive.to_string(), &object.to_string())
                .expect("the service holds the object")
        };
        let opened = kr_crypto::backup::open_archive(
            &reader,
            &producer,
            &writers,
            &ArchiveExpectation {
                archive_id: archive,
                generation: GenerationExpectation::Unverified,
            },
            &descriptor_bytes,
            &stored(descriptor.encrypted_manifest.object_id),
        )
        .expect("this computer's kit opens the generation");
        opened
            .objects()
            .iter()
            .map(|entry| {
                let restored = opened
                    .restore_object(
                        &reader,
                        &producer,
                        entry.object.object_id,
                        &stored(entry.object.object_id),
                    )
                    .expect("a member opens");
                (entry.filename.clone(), restored.plaintext.expose().to_vec())
            })
            .collect()
    }
}

/// The host on this machine, reached the way the owner's application reaches it.
async fn the_host_as_the_application_reaches_it(rig: &Rig) -> kr_client::recovery::SessionHost {
    let transport = kr_client::ipc::IpcTransport::connect_app(&rig.client_endpoint, build())
        .await
        .expect("the application connects");
    let environment_id = transport.context().environment_id;
    let session = kr_client::Session::start(transport.shared()).expect("a session");
    kr_client::recovery::SessionHost::new(Arc::new(session), environment_id)
}

/// KR-REQ-20.15: a computer that covers the host's backups with its own recovery commits its bundle
/// naming the host's archive, producer and writer, and then the host is set up under that
/// computer's recovery: the generation the host makes afterwards opens with that computer's kit
/// alone. A host already covered is sent nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_kit_of_a_computer_that_covers_the_host_opens_what_the_host_makes_after_it() {
    use kr_client::recovery::{HostCover, cover_host_archive};

    let timer = HeldTimer::held();
    let (rig, session) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let mut computer = Computer::with_recovery_on(&rig).await;
    let host = the_host_as_the_application_reaches_it(&rig).await;
    assert!(rig.controller.backup().setup().expect("a read").is_none());

    let covered = cover_host_archive(
        &host,
        &mut computer.bundles,
        &computer.seed,
        false,
        kr_ipc::now_ms(),
    )
    .await
    .expect("the host is covered");
    let HostCover::Covered(covered) = covered else {
        panic!("the host was left: {covered:?}");
    };
    assert!(!covered.already);
    assert_eq!(covered.replaced, None);
    assert_eq!(covered.kit_fingerprint, computer.fingerprint());

    // The host records the setup under this computer's recipient, for the archive the bundle names.
    let row = rig
        .controller
        .backup()
        .setup()
        .expect("a read")
        .expect("a setup");
    assert_eq!(row.record.archive_id, covered.archive_id);
    assert_eq!(row.record.kit_fingerprint, computer.fingerprint());
    let bundle = computer.bundle_at(&rig);
    assert_eq!(bundle.revision.get(), covered.bundle_revision);
    assert!(
        bundle
            .trusted_writers
            .iter()
            .any(|writer| writer.writer_key_id == rig.writer.key_id())
    );

    // The host backs up, and this computer's kit alone opens it.
    rig.until("the host's first generation is published", |rig| {
        rig.published_of(covered.archive_id) > 0
    })
    .await;
    let members = computer.opens(&rig, covered.archive_id, 1);
    assert!(members.contains_key(&format!("sessions/{session}.json")));

    // Covered already: the host is sent nothing, and the bundle is not written again.
    rig.carrier_passes(2).await;
    let asked = web.arrived().len();
    let written = web.bundle_write(&computer.context.bundle_locator);
    let again = cover_host_archive(
        &host,
        &mut computer.bundles,
        &computer.seed,
        false,
        kr_ipc::now_ms(),
    )
    .await
    .expect("the host is still covered");
    let HostCover::Covered(again) = again else {
        panic!("the host was left: {again:?}");
    };
    assert!(again.already);
    assert_eq!(again.archive_id, covered.archive_id);
    assert_eq!(
        web.bundle_write(&computer.context.bundle_locator),
        written,
        "the bundle already names the archive"
    );
    assert!(
        rig.requested_since(asked)
            .iter()
            .all(|path| path == STATUS || path == SYNC),
        "the host's status reads what the account holds and this computer reads its bundle; no \
         enrolment and no retention change follows"
    );
}

/// KR-REQ-20.15: a host set up under another kit keeps its archive and its recipient, so nothing is
/// declared and nothing is sent unless a replacement is asked for by name; a replacement starts a
/// new archive under this computer's recovery, and the earlier archive keeps what it holds and
/// stays readable with its own kit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_set_up_under_another_kit_is_covered_only_by_a_replacement_asked_for() {
    use kr_client::recovery::{HostCover, Left, cover_host_archive};

    let timer = HeldTimer::held();
    let mut closed = None;
    let rig = Rig::start_with(Arrangement::NORMAL, Arc::clone(&timer), |host| {
        closed = Some(closed_session(host, b"before the cover\r\n", 9_000));
    })
    .await;
    let session = closed.expect("a closed session");
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.set_up();
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;
    let earlier_kit = kr_client::recovery::kit_fingerprint(rig.device.public());

    let mut computer = Computer::with_recovery_on(&rig).await;
    let host = the_host_as_the_application_reaches_it(&rig).await;
    let setup_before = rig.controller.backup().setup().expect("a read");
    let written = web.bundle_write(&computer.context.bundle_locator);
    rig.carrier_passes(2).await;
    let asked = web.arrived().len();

    // Not asked for: the host is left as it is, and the answer names the kit it is set up under.
    let left = cover_host_archive(
        &host,
        &mut computer.bundles,
        &computer.seed,
        false,
        kr_ipc::now_ms(),
    )
    .await
    .expect("an answer");
    assert_eq!(
        left,
        HostCover::Left(Left::OtherKit {
            host_fingerprint: earlier_kit.clone()
        })
    );
    assert_eq!(
        rig.controller.backup().setup().expect("a read"),
        setup_before
    );
    assert_eq!(web.bundle_write(&computer.context.bundle_locator), written);
    assert!(
        rig.requested_since(asked).iter().all(|path| path == STATUS),
        "the host's status reads what the account holds and the host sends nothing else"
    );

    // Asked for: a new archive under this computer's recovery.
    let covered = cover_host_archive(
        &host,
        &mut computer.bundles,
        &computer.seed,
        true,
        kr_ipc::now_ms(),
    )
    .await
    .expect("the host is covered");
    let HostCover::Covered(covered) = covered else {
        panic!("the host was left: {covered:?}");
    };
    assert_eq!(covered.replaced, Some(earlier_kit));
    assert_ne!(covered.archive_id, archive_id());
    rig.until("the new archive's first generation is published", |rig| {
        rig.published_of(covered.archive_id) > 0
    })
    .await;
    let members = computer.opens(&rig, covered.archive_id, 1);
    assert!(members.contains_key(&format!("sessions/{session}.json")));

    // The earlier archive keeps what it published, readable with its own kit, and this computer's
    // bundle does not list it.
    assert!(rig.published(1));
    assert!(
        opened_members_as(
            &rig,
            1,
            &kr_crypto::backup::ArchiveReader::Device(&rig.device)
        )
        .contains_key(&format!("sessions/{session}.json"))
    );
    assert!(
        computer
            .bundle_at(&rig)
            .collections
            .iter()
            .all(|collection| collection.archive_id != archive_id())
    );
}

/// A host that carried the setup out and whose answer was lost is found set up on the next try,
/// which sends it nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_setup_whose_answer_was_lost_is_found_by_the_next_try_which_sends_nothing() {
    use kr_client::recovery::{
        HostBackups, HostCover, RecoveryError, SessionHost, cover_host_archive,
    };

    /// A host that does what it is asked and then does not say so.
    #[derive(Debug)]
    struct Silent(SessionHost);

    impl HostBackups for Silent {
        fn status(&self) -> ServiceFuture<'_, BackupStatusResult> {
            self.0.status()
        }

        fn enable<'a>(
            &'a self,
            params: &'a BackupEnableParams,
        ) -> ServiceFuture<'a, BackupEnableResult> {
            Box::pin(async move {
                self.0.enable(params).await?;
                Err(kr_client::ClientError::Host(ProtocolError::new(
                    ErrorCode::OutcomeUnknown,
                    "the answer did not arrive".to_owned(),
                )))
            })
        }
    }

    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let web = Arc::clone(rig.served.web());
    let mut computer = Computer::with_recovery_on(&rig).await;
    let silent = Silent(the_host_as_the_application_reaches_it(&rig).await);

    let lost = cover_host_archive(
        &silent,
        &mut computer.bundles,
        &computer.seed,
        false,
        kr_ipc::now_ms(),
    )
    .await
    .expect_err("no answer came");
    assert!(matches!(lost, RecoveryError::HostOutcomeUnknown { .. }));
    // It carried the setup out.
    let row = rig
        .controller
        .backup()
        .setup()
        .expect("a read")
        .expect("a setup");
    assert_eq!(row.record.kit_fingerprint, computer.fingerprint());

    rig.carrier_passes(2).await;
    let written = web.bundle_write(&computer.context.bundle_locator);
    let host = the_host_as_the_application_reaches_it(&rig).await;
    let found = cover_host_archive(
        &host,
        &mut computer.bundles,
        &computer.seed,
        false,
        kr_ipc::now_ms(),
    )
    .await
    .expect("the setup is found");
    let HostCover::Covered(found) = found else {
        panic!("the host was left: {found:?}");
    };
    assert!(found.already);
    assert_eq!(found.archive_id, row.record.archive_id);
    assert_eq!(web.bundle_write(&computer.context.bundle_locator), written);
}

/// A host that refuses the setup for now has recorded nothing and may yet: the entry the bundle
/// makes for its archive stays, as it does for an answer that was lost, and the next try finds the
/// host as it is. A host that refuses it in its definite word has recorded nothing and will not, so
/// the entry is taken out again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_setup_the_host_refuses_for_now_keeps_the_archive_the_bundle_names() {
    use kr_client::recovery::{
        HostBackups, HostCover, RecoveryError, SessionHost, cover_host_archive,
    };

    /// A host that answers the setup with this refusal and does nothing.
    #[derive(Debug)]
    struct Refusing(SessionHost, ErrorCode);

    impl HostBackups for Refusing {
        fn status(&self) -> ServiceFuture<'_, BackupStatusResult> {
            self.0.status()
        }

        fn enable<'a>(
            &'a self,
            _params: &'a BackupEnableParams,
        ) -> ServiceFuture<'a, BackupEnableResult> {
            let code = self.1;
            Box::pin(async move {
                Err(kr_client::ClientError::Host(ProtocolError::new(
                    code,
                    "the host answered".to_owned(),
                )))
            })
        }
    }

    let timer = HeldTimer::held();
    let (rig, _) = a_host_to_set_up(&timer).await;
    let mut computer = Computer::with_recovery_on(&rig).await;
    let before = computer.bundle_at(&rig).collections.len();

    let definite = Refusing(
        the_host_as_the_application_reaches_it(&rig).await,
        ErrorCode::PermissionDenied,
    );
    let refused = cover_host_archive(
        &definite,
        &mut computer.bundles,
        &computer.seed,
        false,
        kr_ipc::now_ms(),
    )
    .await
    .expect_err("the host refuses the setup");
    assert!(matches!(refused, RecoveryError::Service(_)), "{refused:?}");
    assert_eq!(
        computer.bundle_at(&rig).collections.len(),
        before,
        "a definite refusal takes the entry out again"
    );

    let for_now = Refusing(
        the_host_as_the_application_reaches_it(&rig).await,
        ErrorCode::RateLimited,
    );
    let unsettled = cover_host_archive(
        &for_now,
        &mut computer.bundles,
        &computer.seed,
        false,
        kr_ipc::now_ms(),
    )
    .await
    .expect_err("the host cannot take the setup now");
    assert!(
        matches!(unsettled, RecoveryError::HostOutcomeUnknown { .. }),
        "{unsettled:?}"
    );
    assert_eq!(
        computer.bundle_at(&rig).collections.len(),
        before + 1,
        "a refusal for now leaves the entry, as a lost answer does"
    );
    assert!(rig.controller.backup().setup().expect("a read").is_none());

    // The next try, on the host as it is, sets it up.
    let host = the_host_as_the_application_reaches_it(&rig).await;
    let covered = cover_host_archive(
        &host,
        &mut computer.bundles,
        &computer.seed,
        false,
        kr_ipc::now_ms(),
    )
    .await
    .expect("the host is covered");
    let HostCover::Covered(covered) = covered else {
        panic!("the host was left: {covered:?}");
    };
    assert!(!covered.already);
    let row = rig
        .controller
        .backup()
        .setup()
        .expect("a read")
        .expect("a setup");
    assert_eq!(row.record.archive_id, covered.archive_id);
}

/// KR-REQ-20.18: an archive the host made exports as one file of ciphertext that this computer
/// writes after reading the service with its account, and a host that holds nothing but the kit and
/// that file restores the session the host backed up, byte for byte.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_archive_the_host_made_exports_as_a_file_that_the_kit_alone_restores() {
    use kr_client::pairing::checkpoint::Held;
    use kr_client::recovery::{
        AccountSource, CandidateState, ExportSource, FilesRestore, HostCover, MemberRole,
        OfflineExport, cover_host_archive,
    };

    let timer = HeldTimer::held();
    let (rig, session) = a_host_to_set_up(&timer).await;
    let mut computer = Computer::with_recovery_on(&rig).await;
    let host = the_host_as_the_application_reaches_it(&rig).await;
    let HostCover::Covered(covered) = cover_host_archive(
        &host,
        &mut computer.bundles,
        &computer.seed,
        false,
        kr_ipc::now_ms(),
    )
    .await
    .expect("the host is covered") else {
        panic!("the host was left");
    };
    rig.until("the host's first generation is published", |rig| {
        rig.published_of(covered.archive_id) > 0
    })
    .await;

    // This computer reads the service with its account, lists what the bundle names, and exports.
    let origin = GatewayOrigin::new(rig.served.origin()).expect("the service's origin");
    let http = HttpService::with(
        origin.clone(),
        kr_client::services::HttpDeadlines::default(),
        managed_response_limits(),
    )
    .expect("a transport");
    let source = Arc::new(AccountSource::new(
        origin,
        Arc::new(http),
        Arc::new(Owner {
            key: AuthorisationKeyPair::generate().expect("a key"),
        }),
        Arc::new(Bearer(TOKEN.to_owned())),
    ));
    let kit = computer
        .seed
        .to_kit(vec![rig.origin()], computer.context.bundle_locator.clone());
    let listed = FilesRestore::archives(kit.clone(), Arc::clone(&source) as _, &Held::Absent)
        .await
        .expect("the archives are listed");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].archive_id, covered.archive_id);
    assert!(matches!(
        &listed[0].newest,
        CandidateState::Newest(newest) if newest.generation.get() == 1
    ));
    let export = FilesRestore::prepare(
        kit.clone(),
        Arc::clone(&source) as _,
        Some(covered.archive_id),
        None,
        &Held::Absent,
    )
    .await
    .expect("a plan")
    .export()
    .await
    .expect("an export");
    let file = export.to_canonical_bytes().expect("canonical bytes");
    assert!(
        !file
            .windows(b"a line".len())
            .any(|window| window == b"a line"),
        "the file holds ciphertext and nothing in the clear"
    );

    // With the file and the kit alone: the session the host backed up, byte for byte.
    let from_file = FilesRestore::prepare(
        kit,
        Arc::new(ExportSource::new(
            OfflineExport::from_canonical_slice(&file).expect("the file reads back"),
        )),
        None,
        None,
        &Held::Absent,
    )
    .await
    .expect("a restore from the file");
    let planned: Vec<_> = from_file.plan().restored().collect();
    let (member, _, _) = planned
        .iter()
        .find(|(_, _, role)| *role == MemberRole::Session)
        .expect("the session is in the plan");
    let exported = from_file
        .member(member.object_id)
        .await
        .expect("the member opens");
    let document: serde_json::Value =
        serde_json::from_slice(exported.expose()).expect("a session export");
    assert_eq!(document["format"], "kalareach-session-export/2");
    assert!(
        document["output"]["chunks"]
            .as_array()
            .is_some_and(|chunks| !chunks.is_empty()),
        "{session}: the output came back"
    );
}

// ---------------------------------------------------------------------------------------------
// The host's own history, against a Worker on this machine.
// ---------------------------------------------------------------------------------------------

/// The daemon's relay of a restore's reads, as a restore source: what `kr backup restore` reads
/// through, over the daemon's local socket.
#[derive(Debug)]
struct Relay {
    endpoint: kr_ipc::paths::Endpoint,
}

impl Relay {
    async fn ask(&self, params: BackupReadParams) -> kr_client::Result<BackupReadResult> {
        relay_read(&self.endpoint, &params)
            .await
            .map_err(kr_client::ClientError::Host)
    }
}

impl kr_client::recovery::RestoreSource for Relay {
    fn service(&self) -> ServiceFuture<'_, kr_client::recovery::SourceService> {
        Box::pin(async move {
            match self.ask(BackupReadParams::Service {}).await? {
                BackupReadResult::Service { origin, sign_in } => {
                    assert_eq!(sign_in, BackupSignIn::Usable);
                    Ok(kr_client::recovery::SourceService {
                        // The daemon of this suite treats its stand-in as the managed service.
                        managed_origin: origin.clone(),
                        origin,
                        sign_in: kr_client::recovery::SourceSignIn::Usable,
                    })
                }
                other => panic!("the daemon answered a service read with {other:?}"),
            }
        })
    }

    fn bundle<'a>(
        &'a self,
        locator: &'a str,
    ) -> ServiceFuture<'a, kr_client::services::SyncFetched> {
        Box::pin(async move {
            let locator: Uuid = locator.parse().expect("an identifier");
            match self.ask(BackupReadParams::Bundle { locator }).await? {
                BackupReadResult::Bundle {
                    bundle:
                        BackupBundle::Held {
                            write_sequence,
                            revision,
                            recovery,
                            ciphertext,
                        },
                } => {
                    let recovery = recovery.0.map(kr_client::services::SyncRecoveryId::new);
                    Ok(kr_client::services::SyncFetched::Held {
                        position: kr_client::services::SyncPosition::at(
                            write_sequence.get(),
                            kr_client::services::SyncRevision::new(
                                revision.0.expect("a bundle write has a name"),
                            ),
                            recovery,
                        ),
                        ciphertext: ciphertext.as_slice().to_vec(),
                    })
                }
                BackupReadResult::Bundle {
                    bundle: BackupBundle::Absent { recovery },
                } => Ok(kr_client::services::SyncFetched::Absent {
                    recovery: recovery.0.map(kr_client::services::SyncRecoveryId::new),
                }),
                other => panic!("the daemon answered a bundle read with {other:?}"),
            }
        })
    }

    fn generation<'a>(
        &'a self,
        archive_id: ArchiveId,
        checkpoint: Option<&'a ArchiveCheckpoint>,
    ) -> ServiceFuture<'a, Option<kr_protocol::archive::BackupGenerationPublication>> {
        Box::pin(async move {
            match self
                .ask(BackupReadParams::Generation {
                    archive_id,
                    checkpoint: Nullable(checkpoint.cloned()),
                })
                .await?
            {
                BackupReadResult::Generation { publication } => Ok(publication.0),
                other => panic!("the daemon answered a generation read with {other:?}"),
            }
        })
    }

    fn object(
        &self,
        archive_id: ArchiveId,
        object: BackupObjectId,
        offset: u64,
        length: u64,
    ) -> ServiceFuture<'_, Vec<u8>> {
        Box::pin(async move {
            match self
                .ask(BackupReadParams::Object {
                    archive_id,
                    object_id: object,
                    offset: kr_protocol::scalars::U64::new(offset),
                    length: kr_protocol::scalars::U64::new(length),
                })
                .await?
            {
                BackupReadResult::Object { bytes } => Ok(bytes.as_slice().to_vec()),
                other => panic!("the daemon answered an object read with {other:?}"),
            }
        })
    }
}

/// The daemon's relay of the write that records a verified generation in the bundle.
#[derive(Debug)]
struct RelayBundles {
    endpoint: kr_ipc::paths::Endpoint,
    environment: kr_protocol::ids::EnvironmentId,
}

impl kr_client::recovery::BundleWriter for RelayBundles {
    fn write<'a>(
        &'a self,
        write: kr_client::recovery::BundleWrite<'a>,
    ) -> ServiceFuture<'a, kr_client::recovery::BundleWritten> {
        use kr_protocol::backup_bundle::{
            BackupBundlePlace, BackupBundleWriteParams, BackupBundleWriteResult,
        };
        use kr_protocol::scalars::U64;

        Box::pin(async move {
            let place = |position: kr_client::services::SyncPosition| BackupBundlePlace {
                write_sequence: U64::new(position.write_sequence),
                revision: Nullable(position.revision.0.map(|revision| revision.get())),
                recovery: Nullable(position.recovery().map(|recovery| recovery.get())),
            };
            let params = BackupBundleWriteParams {
                locator: write.locator.parse().expect("an identifier"),
                expected: place(write.expected),
                request_id: write.request_id,
                signed_at_ms: TimestampMs::new(write.signed_at_ms),
                sealed_bundle: kr_protocol::scalars::Bytes::new(write.sealed.to_vec()),
            };
            let mut client = LocalClient::connect(&self.endpoint, LocalClientKind::Cli, build())
                .await
                .expect("connects");
            let answered: BackupBundleWriteResult = client
                .mutate(
                    Method::BackupBundleWrite,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget::environment(self.environment),
                    &params,
                )
                .await
                .expect("the call reaches the daemon")
                .map_err(kr_client::ClientError::Host)?
                .to_typed()
                .expect("a result of the declared shape");
            Ok(match answered {
                BackupBundleWriteResult::Written { place } => {
                    kr_client::recovery::BundleWritten::Written(
                        kr_client::services::SyncPosition::at(
                            place.write_sequence.get(),
                            kr_client::services::SyncRevision::new(
                                place.revision.0.expect("a write has a name"),
                            ),
                            place
                                .recovery
                                .0
                                .map(kr_client::services::SyncRecoveryId::new),
                        ),
                    )
                }
                BackupBundleWriteResult::Conflict { .. } => {
                    kr_client::recovery::BundleWritten::Conflict
                }
                BackupBundleWriteResult::Wait {
                    retry_after_seconds,
                } => kr_client::recovery::BundleWritten::Wait {
                    seconds: retry_after_seconds.get(),
                },
            })
        })
    }
}

/// KR-REQ-18.05 and 20.22, through the daemon's production path against a Worker on this machine:
/// the host's own history, a closed session with output, is backed up by the daemon's producer once
/// the owner's setup has made the kit; a host that holds nothing but the kit restores the session
/// through the daemon's relay, byte for byte, and records the generation it verified in the bundle
/// at the Worker; and, with the account's retention at two daily snapshots, the daemon deletes the
/// objects of the generation pushed out, which the Worker holds as tombstones that are still
/// charged.
///
/// Two parts are stood in. Where the account's token comes from: the Worker's development-only
/// sign-in wrote it, and the daemon is signed in with it before it starts. And the generations after
/// the first: the producer makes one a day, so the generations that push the first one out of two
/// snapshots (the second and the third) are sealed by the test and admitted to the daemon's
/// uploader directly; the daemon's carrier sends them and its uploader deletes what the chain no
/// longer holds, which is the path the leg shows. The carrier waits on a timer that runs by itself.
/// Ignored unless it is asked for, so an ordinary run of this workspace
/// sends nothing anywhere; `scripts/e2e-backup.sh` starts the Worker and runs it:
///
/// ```text
/// KR_DEPLOYED_ORIGIN=http://127.0.0.1:<port> KR_BACKUP_TOKENS=<file> \
///   cargo test -p kr-controller --test managed_storage a_closed_sessions_history -- --ignored
/// ```
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "runs only against a Worker on this machine named by KR_DEPLOYED_ORIGIN and KR_BACKUP_TOKENS"]
async fn a_closed_sessions_history_is_backed_up_by_the_daemon_to_a_local_worker_and_restored_with_only_the_kit()
 {
    use kr_client::pairing::checkpoint::Held;
    use kr_client::recovery::{FilesRestore, MemberRole, parse_kit};

    let (Some(origin), Some(tokens)) = (
        std::env::var("KR_DEPLOYED_ORIGIN").ok(),
        std::env::var_os("KR_BACKUP_TOKENS"),
    ) else {
        panic!("KR_DEPLOYED_ORIGIN and KR_BACKUP_TOKENS name the Worker to ask");
    };
    let tokens: serde_json::Value =
        serde_json::from_slice(&std::fs::read(tokens).expect("the tokens file")).expect("tokens");
    let secret = tokens[&origin]["write"]
        .as_str()
        .expect("a backup.write token for this origin")
        .to_owned();
    let gateway = GatewayOrigin::new(origin.clone()).expect("the Worker's origin");

    // The host: a closed session with output in its registry and spool, the Worker selected as its
    // storage service, and the account signed in with the token the Worker's sign-in wrote.
    let host = kr_ipc::testing::TempHost::create();
    let output: &[u8] = b"first line\r\nsecond line\r\n";
    let session = closed_session(&host, output, 9_000);
    write_document(&host, Some(&origin));
    keep_sign_in(&host, &origin, &secret, &["openid", "backup.write"], 3600).await;
    let (controller, endpoint, _serving) = start_daemon(&host, HeldTimer::automatic()).await;
    let writer = daemon_writer(&host);
    let producer = daemon_producer(&host);

    // The owner sets backups up from a kit it made, as the command does.
    let archive = ArchiveId::new(kr_ipc::new_uuid());
    let made = kr_client::recovery::prepare_setup(&kr_client::recovery::SetupInputs {
        origin: gateway.as_str(),
        archive_id: archive,
        writer: (writer.key_id(), *writer.public()),
        producer: (producer.key_id(), *producer.public()),
        enabled_at_ms: kr_ipc::now_ms(),
        replace: false,
    })
    .expect("a setup is prepared");
    assert!(
        matches!(
            enable_at(&endpoint, host.environment_id(), &made.params).await,
            BackupEnableResult::Enabled { .. }
        ),
        "the Worker takes the bundle, the writer and the setup"
    );

    // The daemon's producer makes the host's first generation and the carrier sends it.
    let published = |generation: u64| {
        controller
            .backup()
            .generation(archive, BackupGeneration::new(generation))
            .expect("the store reads")
            .is_some_and(|record| {
                record.production == Production::Complete && record.remote == Remote::Published
            })
    };
    let runtime = controller.backup_runtime().expect("a carrier");
    let mut passes = runtime.passes();
    within(
        "the host's first generation is published at the Worker",
        async {
            while !published(1) {
                passes.changed().await.expect("the carrier is running");
            }
        },
    )
    .await;

    // A host that holds nothing but the kit restores it through the daemon's relay.
    let kit = parse_kit(&made.kit).expect("the kit");
    let relay = Arc::new(Relay {
        endpoint: endpoint.clone(),
    });
    let prepared = FilesRestore::prepare(kit.clone(), relay, Some(archive), None, &Held::Absent)
        .await
        .expect("the kit opens the bundle and the host's generation at the Worker");
    assert_eq!(prepared.plan().generation.get(), 1);
    let (member, _, _) = prepared
        .plan()
        .restored()
        .find(|(_, _, role)| *role == MemberRole::Session)
        .expect("the session is in the plan");
    let restored = prepared
        .member(member.object_id)
        .await
        .expect("the session opens");
    let document: serde_json::Value =
        serde_json::from_slice(restored.expose()).expect("a session export");
    assert_eq!(document["format"], "kalareach-session-export/2");
    let read_back: Vec<u8> = document["output"]["chunks"]
        .as_array()
        .expect("chunks")
        .iter()
        .flat_map(|chunk| {
            kr_protocol::scalars::from_base64url(chunk["base64url"].as_str().expect("text"))
                .expect("decodes")
        })
        .collect();
    assert_eq!(
        read_back, output,
        "the session {session} comes back byte for byte"
    );

    // The restore records the generation it verified in the bundle, at the Worker.
    let recorded = prepared
        .record_checkpoint(
            &RelayBundles {
                endpoint: endpoint.clone(),
                environment: host.environment_id(),
            },
            kr_ipc::now_ms(),
        )
        .await
        .expect("the checkpoint is recorded at the Worker");
    assert!(matches!(
        recorded,
        kr_client::recovery::CheckpointRecorded::Written { bundle_revision: 2 }
    ));
    let seed = kr_crypto::kdf::RecoverySeed::from_kit(&kit).expect("the seed");
    let context = kit
        .context(gateway.as_str())
        .expect("the kit names the origin");
    let read = relay_read(
        &endpoint,
        &BackupReadParams::Bundle {
            locator: made.params.bundle_locator,
        },
    )
    .await
    .expect("the bundle is read");
    let BackupReadResult::Bundle {
        bundle: BackupBundle::Held { ciphertext, .. },
    } = read
    else {
        panic!("the Worker holds the bundle");
    };
    let bundle = kr_crypto::archive::decrypt_recovery_bundle(
        &seed.bundle_key_for(&context).expect("a key"),
        ciphertext.as_slice(),
    )
    .expect("the kit opens the bundle");
    assert_eq!(bundle.revision.get(), 2);
    assert_eq!(
        bundle
            .checkpoints
            .iter()
            .map(|checkpoint| (checkpoint.archive_id, checkpoint.backup_generation.get()))
            .collect::<Vec<_>>(),
        [(archive, 1)],
        "the bundle at the Worker records the generation the restore verified"
    );
    assert!(
        bundle
            .trusted_writers
            .iter()
            .any(|trusted| trusted.writer_key_id == writer.key_id()),
        "what the host's setup put in the bundle is still there"
    );

    // With two daily snapshots recorded for the account, the generations that follow push the first
    // out of the chain, and the daemon deletes its objects: tombstones at the Worker, still charged.
    let http: Arc<dyn ServiceHttp> = Arc::new(
        HttpService::with(
            gateway.clone(),
            kr_client::services::HttpDeadlines::default(),
            managed_response_limits(),
        )
        .expect("a transport"),
    );
    let owner = Arc::new(Owner {
        key: AuthorisationKeyPair::generate().expect("an owner key"),
    });
    let storage = kr_client::services::ManagedStorageService::new(
        gateway,
        Arc::clone(&http),
        Arc::clone(&owner) as _,
    )
    .presenting(Arc::new(Bearer(secret)));
    let status = kr_client::services::StorageService::status(&storage)
        .await
        .expect("the account's storage status");
    kr_client::services::StorageService::set_retention(
        &storage,
        &kr_client::services::RetentionChange {
            backup: kr_client::services::BackupState::On,
            daily_snapshots: Some(2),
            expected_revision: status.retention_revision,
        },
    )
    .await
    .expect("two daily snapshots are recorded");
    let first_objects = controller
        .backup()
        .objects(archive, BackupGeneration::new(1))
        .expect("a read")
        .len() as u64;
    assert!(
        first_objects >= 2,
        "the session, the configuration and the manifest"
    );
    let (sender, device) = (
        StoredEnvelopeKeyPair::generate().expect("a producer key"),
        StoredEnvelopeKeyPair::generate().expect("a recipient key"),
    );
    for generation in [2u8, 3] {
        seal_and_admit(
            &controller,
            &writer,
            (&sender, &device),
            archive,
            u64::from(generation),
            &[(generation, plaintext(2048))],
            false,
        );
        within("the generation is published at the Worker", async {
            while !published(u64::from(generation)) {
                passes.changed().await.expect("the carrier is running");
            }
        })
        .await;
    }
    within(
        "the daemon deletes the generation pushed out of the chain",
        async {
            loop {
                let held = kr_client::services::StorageService::status(&storage)
                    .await
                    .expect("the account's storage status");
                if held.tombstoned.objects > 0 {
                    assert_eq!(
                        held.tombstoned.objects, first_objects,
                        "exactly the first generation's objects are tombstones"
                    );
                    assert!(held.tombstoned.bytes > 0, "a tombstone is still charged");
                    break;
                }
                passes.changed().await.expect("the carrier is running");
            }
        },
    )
    .await;
    eprintln!(
        "history: the daemon backed up a closed session, a kit alone restored it and recorded its generation, and the generation pushed out of two snapshots is a tombstone ({origin})"
    );
}

// ---------------------------------------------------------------------------------------------
// The person deletes a copy that privacy mode lists as having left the host.
// ---------------------------------------------------------------------------------------------

/// The reference `privacy.status` lists a backup generation of the setup's archive under.
fn reference_of(generation: u64) -> String {
    format!("{} generation {generation}", archive_id())
}

/// The copy `privacy.status` lists for a generation of the setup's archive.
fn listed(report: &PrivacyReport, generation: u64) -> &PrivacyExported {
    let reference = reference_of(generation);
    report
        .exported
        .iter()
        .find(|copy| copy.reference == reference)
        .unwrap_or_else(|| panic!("{reference} is listed: {:?}", report.exported))
}

impl Rig {
    /// Records the owner's setup for a host whose first `made` generations the test admitted
    /// itself, so that the producer numbers the next after them.
    fn set_up_after(&self, made: u64) {
        self.set_up();
        self.controller
            .backup()
            .raise_generation_counter(archive_id(), BackupGeneration::new(made))
            .expect("the count of generations is raised");
    }

    /// Whether the service holds `object` of the setup's archive.
    fn held_at_the_service(&self, object: BackupObjectId) -> bool {
        self.served
            .web()
            .stored(&archive_id().to_string(), &object.to_string())
            .is_some()
    }

    /// The daemon's rows for the objects of one generation.
    fn objects_of(&self, generation: u64) -> Vec<kr_controller::backup::store::ObjectRecord> {
        self.controller
            .backup()
            .objects(archive_id(), BackupGeneration::new(generation))
            .expect("the store reads")
    }
}

/// The objects the service holds of generation 1 and of generation 2 in
/// [`a_host_that_backed_up_twice`]: two members and the manifest, and one member and the manifest.
fn first_objects() -> [BackupObjectId; 3] {
    [object_id(1), object_id(2), object_id(0xf1)]
}

fn second_objects() -> [BackupObjectId; 2] {
    [object_id(3), object_id(0xf2)]
}

/// A daemon whose generations 1 and 2 are published at the service, and whose timer is held.
async fn a_host_that_backed_up_twice(timer: Arc<HeldTimer>) -> Rig {
    let rig = Rig::start(Arrangement::NORMAL, timer).await;
    rig.admit(1, &[(1, plaintext(2048)), (2, plaintext(1024))]);
    rig.until("generation 1 is published", |rig| rig.published(1))
        .await;
    rig.admit_to_an_enrolled_archive(2, &[(3, plaintext(2048))]);
    rig.until("generation 2 is published", |rig| rig.published(2))
        .await;
    rig
}

/// KR-REQ-24.29: privacy mode lists a published generation of the host's own archive as a copy the
/// person can have deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn privacy_mode_lists_each_published_generation_as_one_the_person_can_have_deleted() {
    let rig = a_host_that_backed_up_twice(HeldTimer::held()).await;
    rig.set_up_after(2);
    rig.fence().await;

    let report = rig.privacy_report().await;
    for generation in [1, 2] {
        let copy = listed(&report, generation);
        assert_eq!(copy.kind, "backup archive");
        assert!(copy.deletable, "{copy:?}");
    }
}

/// KR-REQ-24.29 and KR-ACC-033: under privacy mode, the person's deletion of one
/// generation asks the service to delete every object of that generation, and no object of another
/// generation or of another collection of the account. Privacy mode stays on and the report says
/// what became of the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_generation_the_person_deletes_under_privacy_mode_goes_from_the_service_and_nothing_else_does()
 {
    let rig = a_host_that_backed_up_twice(HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    let other = object_id(0x77);
    web.put_object(
        &archive_two().to_string(),
        &other.to_string(),
        ACCOUNT,
        vec![7; 64],
    );
    rig.set_up_after(2);
    rig.fence().await;
    assert_eq!(web.requests_to(DELETE), 0, "the fence deletes nothing");

    let answer = rig
        .delete_retained(&reference_of(1))
        .await
        .expect("the deletion is asked");
    assert!(answer.deleted, "the service confirmed every object");
    assert!(answer.report.enabled, "privacy mode stays on");

    for object in first_objects() {
        assert!(!rig.held_at_the_service(object), "{object} is deleted");
    }
    for object in second_objects() {
        assert!(rig.held_at_the_service(object), "{object} is not asked for");
    }
    assert!(
        web.stored(&archive_two().to_string(), &other.to_string())
            .is_some(),
        "another collection of the account is untouched"
    );
    assert_eq!(web.requests_to(DELETE), first_objects().len());
    assert!(
        rig.objects_of(1)
            .iter()
            .all(|object| object.released_at_ms.is_some())
    );

    let deleted = listed(&answer.report, 1);
    assert_eq!(
        deleted.kind,
        "backup archive, deleted and awaiting removal at the service"
    );
    assert!(!deleted.deletable);
    let kept = listed(&answer.report, 2);
    assert_eq!(kept.kind, "backup archive");
    assert!(kept.deletable);
}

/// KR-REQ-24.29: a copy the host cannot ask the service to delete, and a reference the
/// list does not hold, are refused by their codes and send nothing. The control is the same call
/// once the host has its setup.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deletion_the_host_cannot_make_is_refused_and_sends_nothing() {
    let rig = a_host_that_backed_up_twice(HeldTimer::held()).await;
    let web = Arc::clone(rig.served.web());
    rig.fence().await;

    // With no setup the generations are listed and none is offered for deletion.
    let report = rig.privacy_report().await;
    assert!(!listed(&report, 1).deletable);
    assert_eq!(
        rig.delete_retained(&reference_of(1))
            .await
            .expect_err("a host with no setup deletes nothing")
            .code,
        ErrorCode::PermissionDenied
    );
    for reference in [
        "no such copy".to_owned(),
        reference_of(3),
        format!("{} generation 1", archive_two()),
    ] {
        assert_eq!(
            rig.delete_retained(&reference)
                .await
                .expect_err("the list holds nothing under that reference")
                .code,
            ErrorCode::InvalidArgument,
            "{reference}"
        );
    }
    assert_eq!(web.requests_to(DELETE), 0);
    for object in first_objects().into_iter().chain(second_objects()) {
        assert!(rig.held_at_the_service(object), "{object}");
    }

    // The control: the setup is recorded and the same call deletes.
    rig.set_up_after(2);
    assert!(
        rig.delete_retained(&reference_of(1))
            .await
            .expect("asked")
            .deleted
    );

    // A copy that is deleted is not one to delete again, and nothing more is sent for it.
    assert_eq!(
        rig.delete_retained(&reference_of(1))
            .await
            .expect_err("a copy already deleted is not deletable")
            .code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(web.requests_to(DELETE), first_objects().len());
}

/// KR-REQ-10.02 and KR-REQ-24.29: a deletion that a host cannot ask for, because the proxy setting
/// of its machine closed its route to the storage service its document selects, is refused with the
/// reason of the closure and not with the sentence of a host that selects no storage service. The
/// control is the same call over the same tree once the document selects no storage service. The
/// generation is listed as one to delete in both, since the store holds it on the disk whatever the
/// route.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deletion_on_a_host_whose_route_is_closed_is_refused_with_the_reason_of_the_closure() {
    let rig = a_host_that_backed_up_twice(HeldTimer::held()).await;
    rig.set_up_after(2);
    rig.fence().await;
    let (host, served, timer) = rig.stop().await;
    let reference = reference_of(1);

    // The host starts again over the same tree, its document selects the same storage service and
    // follows the settings of a machine that names a script, so its route is closed.
    write_document_following_the_machine(&host, served.origin());
    let controller = kr_controller::testing::with_platform_settings(
        Arc::new(AScriptIsSet),
        try_start_controller(&host, Arc::clone(&timer), None),
    )
    .await
    .unwrap_or_else(|error| panic!("the daemon starts: {error}"));
    let (endpoint, serving) = serve_locally(&host, &controller);
    assert!(
        controller.backup_runtime().is_none(),
        "a closed route builds no carrier"
    );
    assert!(
        listed(&privacy_report_at(&endpoint).await, 1).deletable,
        "the store offers the copy for deletion"
    );
    let refused = delete_retained_at(&endpoint, host.environment_id(), &reference)
        .await
        .expect_err("a host with a closed route asks nothing of the service");
    assert_eq!(refused.code, ErrorCode::HostNotConfigured);
    assert!(
        refused.message.contains("route to services closed"),
        "the refusal says the route is closed: {}",
        refused.message
    );
    assert!(
        !refused.message.contains("selects no storage service"),
        "the refusal does not say the document selects no storage: {}",
        refused.message
    );
    assert_eq!(
        served.web().requests_to(DELETE),
        0,
        "nothing was asked of the service"
    );
    serving.abort();
    let _ = serving.await;
    drop(controller);

    // The control: the same tree under a document that selects no storage service says so.
    write_document(&host, None);
    let (controller, endpoint, _serving) = start_daemon(&host, timer).await;
    assert!(controller.backup_runtime().is_none());
    assert!(listed(&privacy_report_at(&endpoint).await, 1).deletable);
    let refused = delete_retained_at(&endpoint, host.environment_id(), &reference)
        .await
        .expect_err("a host that selects no storage service asks nothing of one");
    assert_eq!(refused.code, ErrorCode::HostNotConfigured);
    assert!(
        refused.message.contains("selects no storage service"),
        "{}",
        refused.message
    );
    assert!(
        !refused.message.contains("route to services closed"),
        "{}",
        refused.message
    );
    assert_eq!(served.web().requests_to(DELETE), 0);
}

/// KR-REQ-24.29: an answer the service did not give leaves the deletion asked and not
/// confirmed, and the list says so. Once the service answers again the deletion is confirmed, by
/// the call that asks again or by a pass of the carrier that was already owed, which sends the
/// request that stays written down. Which of the two it was is not decided here; that a second ask
/// is what sends is held by the case that follows, where no pass is owed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deletion_whose_answer_was_lost_is_shown_as_asked_and_completes_when_asked_again() {
    let rig = a_host_that_backed_up_twice(HeldTimer::held()).await;
    rig.set_up_after(2);
    rig.fence().await;

    let first = rig
        .delete_retained_while_answers_are_lost(&reference_of(1))
        .await
        .expect("the call is answered");
    assert!(!first.deleted, "the service has not confirmed");
    let shown = listed(&first.report, 1);
    assert_eq!(
        shown.kind,
        "backup archive, deletion asked and not yet confirmed"
    );
    assert!(shown.deletable, "it can be asked again");
    assert!(
        rig.objects_of(1)
            .iter()
            .all(|object| object.deletion_asked_at_ms.is_some()),
        "every object of the generation was written down before a request left"
    );
    for object in second_objects() {
        assert!(rig.held_at_the_service(object), "{object} is not asked for");
    }

    // The service answers again, so the request asked for again is confirmed: by this call, or by
    // a pass of the carrier that was already owed and sent first, in which case there is nothing
    // left to ask for and the call is refused.
    rig.served.web().mend();
    let confirmed = |rig: &Rig| {
        rig.objects_of(1)
            .iter()
            .all(|object| object.released_at_ms.is_some())
    };
    match rig.delete_retained(&reference_of(1)).await {
        Ok(second) => assert!(second.deleted),
        Err(refused) => assert!(
            confirmed(&rig),
            "asked again and refused, though the service has not confirmed: {refused:?}"
        ),
    }
    assert!(confirmed(&rig));
    for object in second_objects() {
        assert!(rig.held_at_the_service(object), "{object} is not asked for");
    }
}

/// KR-REQ-24.29: asking again under privacy mode sends what is still unanswered and confirms it,
/// and nothing but that ask does. The first ask's answers are lost and the daemon is restarted:
/// while privacy mode stays on the restarted host sends nothing the person has not just asked for,
/// so no pass of its carrier is owed the deletion, and the deletion is confirmed only if the second
/// ask itself sends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_ask_sends_what_is_still_unanswered_when_no_pass_is_owed_it() {
    let rig = a_host_that_backed_up_twice(HeldTimer::held()).await;
    rig.set_up_after(2);
    rig.fence().await;
    assert!(
        !rig.delete_retained_while_answers_are_lost(&reference_of(1))
            .await
            .expect("the call is answered")
            .deleted
    );

    // The requests the first daemon sent are counted once its carrier has ended, and the service
    // answers the restarted daemon's.
    let environment = rig.host.environment_id();
    let mut ended = rig.controller.backup_runtime().expect("a carrier").passes();
    let (host, served, timer) = rig.stop().await;
    within("the first daemon's carrier ends", async {
        while ended.changed().await.is_ok() {}
    })
    .await;
    let sent = served.web().requests_to(DELETE);
    served.web().mend();
    let (controller, endpoint, _serving) = start_daemon(&host, timer).await;

    // The restarted carrier has looked, and sent nothing it was not just asked for, and no pass is
    // owed it when the second ask comes: it waits with nothing standing, which is no permit on any
    // of its three signals and no pass in hand. The restart leaves the fence's permit, and the
    // carrier's first pass takes none, so that is not a state to count calls to: the carrier says
    // when it has reached it. Nothing else signals it here, since its timer is held, privacy mode
    // stops production before it signals the carrier, and no step is owed the fence. So only the
    // second ask's own wake can start the pass that sends.
    let runtime = controller.backup_runtime().expect("a carrier");
    let mut settled = runtime.waits_with_nothing_standing();
    within("the restarted carrier waits with nothing standing", async {
        settled
            .wait_for(|settled| *settled)
            .await
            .expect("the carrier runs");
    })
    .await;
    assert_eq!(served.web().requests_to(DELETE), sent);
    let confirmed = || {
        controller
            .backup()
            .objects(archive_id(), BackupGeneration::new(1))
            .expect("the store reads")
            .iter()
            .all(|object| object.released_at_ms.is_some())
    };
    assert!(
        !confirmed(),
        "the deletion is not confirmed before it is asked again"
    );

    // Nothing else can confirm it: the call is answered, and it is the call's own pass that sent.
    let second = delete_retained_at(&endpoint, environment, &reference_of(1))
        .await
        .expect("asked again, and not refused: no pass was owed the deletion");
    assert!(second.deleted, "the second ask confirmed the deletion");
    assert!(confirmed());
    assert!(
        served.web().requests_to(DELETE) >= sent + first_objects().len(),
        "the second ask sent a request for each object that was unanswered"
    );
    for object in second_objects() {
        assert!(
            served
                .web()
                .stored(&archive_id().to_string(), &object.to_string())
                .is_some(),
            "{object} is not asked for"
        );
    }
}

/// KR-REQ-24.29: a deletion asked under privacy mode and not confirmed survives a restart
/// as its written-down request. While privacy mode stays on the restarted host sends nothing the
/// person has not just asked for; once it is off the host sends what was asked, with no second ask.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deletion_asked_under_privacy_mode_is_sent_after_a_restart_once_privacy_mode_is_off() {
    let rig = a_host_that_backed_up_twice(HeldTimer::held()).await;
    rig.set_up_after(2);
    rig.fence().await;
    assert!(
        !rig.delete_retained_while_answers_are_lost(&reference_of(1))
            .await
            .expect("the call is answered")
            .deleted
    );

    // The requests the first daemon sent are counted once its carrier has ended, which is when
    // the count of its passes has no sender left, and the service answers the restarted daemon's.
    let environment = rig.host.environment_id();
    let mut ended = rig.controller.backup_runtime().expect("a carrier").passes();
    let (host, served, timer) = rig.stop().await;
    within("the first daemon's carrier ends", async {
        while ended.changed().await.is_ok() {}
    })
    .await;
    let sent = served.web().requests_to(DELETE);
    served.web().mend();
    let (controller, endpoint, _serving) = start_daemon(&host, timer).await;
    let runtime = controller.backup_runtime().expect("a carrier");
    let mut passes = runtime.passes();

    // Still private: the restarted host looks and sends nothing it was not just asked for. The
    // count is read before the wake, so that a pass that ends at once is one the loop sees.
    let seen = *passes.borrow_and_update();
    runtime.wake();
    within("a pass after the restart", async {
        while *passes.borrow_and_update() <= seen {
            passes.changed().await.expect("the carrier is running");
        }
    })
    .await;
    assert_eq!(served.web().requests_to(DELETE), sent);

    // Off: the request that was written down is sent and confirmed, and nothing else is deleted.
    assert!(set_privacy_at(&endpoint, environment, false).await);
    within("the request is sent and confirmed", async {
        loop {
            let confirmed = controller
                .backup()
                .objects(archive_id(), BackupGeneration::new(1))
                .expect("the store reads")
                .iter()
                .all(|object| object.released_at_ms.is_some());
            if confirmed {
                break;
            }
            passes.changed().await.expect("the carrier is running");
        }
    })
    .await;
    let held = |object: BackupObjectId| {
        served
            .web()
            .stored(&archive_id().to_string(), &object.to_string())
            .is_some()
    };
    for object in second_objects() {
        assert!(held(object), "{object} is not asked for");
    }
    for object in first_objects() {
        assert!(!held(object), "{object} is deleted");
    }
}

/// KR-REQ-24.29: a generation the person is deleting does not count as the backup the
/// host has. When it is the newest, the first pass after privacy mode goes off makes a new
/// generation although nothing changed and a day has not passed, and the service holds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_next_backup_is_made_when_the_newest_generation_was_deleted_by_the_person() {
    let timer = HeldTimer::held();
    let rig = Rig::start(Arrangement::NORMAL, Arc::clone(&timer)).await;
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;
    rig.set_up();
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;
    let before = opened_members(&rig, 1);

    // The answers to the first requests are lost, so the host has not confirmed the deletion when
    // the call answers, and the service answers what the carrier sends after the mend.
    rig.fence().await;
    assert!(
        !rig.delete_retained_while_answers_are_lost(&reference_of(1))
            .await
            .expect("the call is answered")
            .deleted
    );
    web.mend();
    assert!(rig.set_privacy(false).await);

    rig.until("a new generation is published", |rig| rig.published(2))
        .await;
    // Nothing the host holds changed, so the new generation holds what the deleted one held.
    assert_eq!(
        opened_members(&rig, 2)["host/configuration.json"],
        before["host/configuration.json"],
        "the new generation holds the configuration the deleted one held"
    );
    rig.until("the deletion is confirmed", |rig| {
        rig.objects_of(1)
            .iter()
            .all(|object| object.released_at_ms.is_some())
    })
    .await;
    assert!(
        first_object_ids(&rig)
            .iter()
            .all(|object| !rig.held_at_the_service(*object)),
        "the deleted generation's objects are gone from the service"
    );
}

/// The ids of the objects of generation 1 as the daemon's store records them.
fn first_object_ids(rig: &Rig) -> Vec<BackupObjectId> {
    rig.objects_of(1)
        .iter()
        .map(|object| object.object_id)
        .collect()
}

// ---------------------------------------------------------------------------------------------
// A storage service the owner runs.
// ---------------------------------------------------------------------------------------------

/// A host whose document selects a storage service at an `https` origin that is not the managed
/// account service starts, with an account of its own for that service beside the managed one. The
/// daemon here is given no standing for any origin as the account service, so the origin is
/// another service's, as it is for a shipped daemon.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_selects_a_storage_service_its_owner_runs_starts_with_an_account_of_its_own() {
    let host = kr_ipc::testing::TempHost::create();
    write_document(&host, Some("https://owner.example"));
    let controller = try_start_controller(&host, HeldTimer::held(), None)
        .await
        .unwrap_or_else(|error| panic!("the daemon starts: {error}"));

    assert!(
        !Arc::ptr_eq(controller.storage_account(), controller.host_account()),
        "the storage service has an account of its own"
    );
    let storage = controller.storage_account().report();
    assert_eq!(
        storage.service.0.as_deref(),
        Some("https://owner.example"),
        "it is the account at the service the document names"
    );
    assert_eq!(storage.state, AccountState::SignedOut);
    assert_eq!(
        controller.host_account().report().unavailable.0,
        Some(SignInUnavailable::NoManagedService),
        "the managed account is none the host presents: it names no managed service"
    );
}

/// A host whose storage service is one its owner runs, signed in there for storage, is set up there
/// and backs up there: the owner's setup writes the bundle, enrols the writer and turns storage on
/// at that service, the setup is recorded for it, and the carrier uploads a generation and publishes
/// it. Every request carries the account that service issued, the managed account is asked for
/// nothing, and the daemon is given no standing for the service as the account service.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_whose_storage_is_one_its_owner_runs_is_set_up_there_and_backs_up_there() {
    let timer = HeldTimer::held();
    let mut closed = None;
    let rig = Rig::start_on(
        Arrangement {
            enrolled: false,
            backup_on: false,
            ..Arrangement::OWNER_RUN
        },
        Arc::clone(&timer),
        Clocks::system(),
        |host| closed = Some(closed_session(host, b"a line\r\n", 9_000)),
    )
    .await;
    let session = closed.expect("a closed session");
    let web = Arc::clone(rig.served.web());
    within("the first status read", web.requests_reach(STATUS, 1)).await;

    let made = rig.prepared_setup(archive_id(), false);
    let result = rig.enable(&made.params).await;
    assert!(
        matches!(result, BackupEnableResult::Enabled { .. }),
        "{result:?}"
    );
    let row = rig
        .controller
        .backup()
        .setup()
        .expect("a read")
        .expect("a setup");
    assert_eq!(
        row.record.origin,
        rig.origin(),
        "the setup is recorded for the service the owner runs"
    );
    rig.until("the first generation is published", |rig| rig.published(1))
        .await;
    let kit = kr_client::recovery::parse_kit(&made.kit).expect("the kit");
    let seed = kr_crypto::kdf::RecoverySeed::from_kit(&kit).expect("the seed");
    let recipient = seed.recipient().expect("the recipient");
    let members = opened_members_as(
        &rig,
        1,
        &kr_crypto::backup::ArchiveReader::Recovery(&recipient),
    );
    assert!(members.contains_key(&format!("sessions/{session}.json")));

    assert!(
        rig.controller
            .storage_account()
            .token_scopes_asked()
            .iter()
            .any(|scope| scope == "backup.write"),
        "the account of the storage service was asked"
    );
    assert!(
        rig.controller
            .host_account()
            .token_scopes_asked()
            .is_empty(),
        "the managed account was asked for nothing"
    );
    assert!(
        web.arrived()
            .iter()
            .all(|request| request.token.as_deref().is_none_or(|token| token == TOKEN)),
        "only the token of the host's sign-in at the service left the host"
    );
}

/// A host whose storage service is one its owner runs, and which is signed in at it to no account,
/// is told so in the doctor's words for that service, which name it because the managed account can
/// be signed in while the storage account is not, and which sign-in mends it: the storage account's.
/// No request carrying an account leaves the host. A host whose storage is managed keeps the words
/// of the managed account, which `a_token_that_is_not_usable_never_leaves_the_host` reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_signed_in_to_no_account_at_the_storage_service_its_owner_runs_is_told_which_sign_in_mends_it()
 {
    let timer = HeldTimer::held();
    let rig = Rig::start(
        Arrangement {
            token: Token::None,
            ..Arrangement::OWNER_RUN
        },
        Arc::clone(&timer),
    )
    .await;
    rig.admit(1, &[(1, plaintext(2048))]);
    let web = Arc::clone(rig.served.web());
    let (waited, _release) = tokio::select! {
        waited = within("the token is looked at again", timer.next_wait()) => waited,
        () = web.requests_reach(STATUS, 1) => panic!("the host asked the service"),
    };
    assert_eq!(waited, TOKEN_CHECK);
    assert!(
        web.arrived().iter().all(|request| request.token.is_none()),
        "a token left the host"
    );
    let (status, detail) = rig.storage_check().await;
    assert_eq!(status, DoctorStatus::Warning, "{detail}");
    assert!(
        detail.contains(
            "this host is signed in to no account at the storage service its storage.origin \
             names; "
        ),
        "{detail}"
    );
    let remedy = rig.storage_remedy().await;
    assert!(
        remedy.contains("Sign this host in with `kr account sign-in --storage`."),
        "{remedy}"
    );
}

/// A doctor read of the daemon at `endpoint`.
async fn doctor_at(endpoint: &kr_ipc::paths::Endpoint) -> HostDoctorResult {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    client
        .request(Method::HostDoctor, &())
        .await
        .expect("the call reaches the daemon")
        .expect("host.doctor is served on the local socket")
        .to_typed()
        .expect("a result of the declared shape")
}

/// Serves `controller`'s local socket until the returned task is aborted.
fn serve_locally(
    host: &kr_ipc::testing::TempHost,
    controller: &Arc<Controller>,
) -> (
    kr_ipc::paths::Endpoint,
    tokio::task::JoinHandle<kr_controller::Result<()>>,
) {
    let endpoint = host
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let serving = tokio::spawn(
        Arc::clone(controller)
            .serve_clients(Listener::bind(&endpoint).expect("binds the client endpoint")),
    );
    (endpoint, serving)
}

/// Storage that moves between the managed service and one the owner runs. Moved to the owner's
/// service, the managed account stays the host's account for managed voice, the setup recorded at
/// the managed service reads as unusable for the account, the producer holds back, and setting
/// backups up again there makes a setup recorded for the new service. Moved back, the grant for the
/// service the owner runs is presented to nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn storage_that_moves_between_the_managed_service_and_one_the_owner_runs_leaves_each_account_with_its_own()
 {
    // Managed storage, with its setup recorded for the account signed in there.
    let rig = Rig::start(Arrangement::NORMAL, HeldTimer::held()).await;
    rig.set_up();
    let (host, managed, timer) = rig.stop().await;

    // The owner moves storage to a service they run. The broker stays at the managed service, and
    // the host is signed in at the new service with a token that service issued and the managed
    // service does not know.
    const OWNER_TOKEN: &str = "the-owner-run-token";
    let owner = serve().await;
    owner.web().set_backup(true);
    owner.web().issue_grant_token(
        OWNER_TOKEN,
        ACCOUNT,
        "owner-grant",
        &["openid", "backup.write"],
    );
    write_document_selecting(&host, Some(owner.origin()), Some(managed.origin()));
    keep_sign_in(
        &host,
        owner.origin(),
        OWNER_TOKEN,
        &["openid", "backup.write"],
        3600,
    )
    .await;
    let controller =
        try_start_controller(&host, Arc::clone(&timer), Some(managed.origin().to_owned()))
            .await
            .unwrap_or_else(|error| panic!("the daemon starts: {error}"));
    let (endpoint, serving) = serve_locally(&host, &controller);

    // The managed grant is still presented to managed voice, and the grant for the owner's service
    // is not.
    let voice = controller
        .service_clients()
        .managed_inference
        .clone()
        .expect("the managed voice client");
    let before_voice = managed.web().arrived().len();
    // Record the account presented to the broker and return a real refusal before route dispatch.
    managed.web().fail(
        VOICE_METADATA_PATH,
        1,
        Moment::Refuse {
            status: 429,
            code: "RATE_LIMITED",
            retry_after_seconds: None,
        },
    );
    let refused = voice
        .terms()
        .await
        .expect_err("the broker refused the terms request");
    assert_eq!(refused.code(), ErrorCode::RateLimited);
    assert_eq!(refused.service_code(), Some("RATE_LIMITED"));
    assert_eq!(managed.web().requests_to(VOICE_METADATA_PATH), 1);
    let presented: Vec<_> = managed
        .web()
        .arrived()
        .into_iter()
        .skip(before_voice)
        .collect();
    assert!(
        presented
            .iter()
            .any(|request| request.path == VOICE_METADATA_PATH
                && request.token.as_deref() == Some(TOKEN)),
        "the managed token went to managed voice after the move"
    );
    assert!(
        presented
            .iter()
            .all(|request| request.token.as_deref() != Some(OWNER_TOKEN)),
        "the owner's token went to no managed request"
    );

    // The setup was made for the managed service, so the host holds back and says so.
    let status = status_at(&endpoint).await;
    assert_eq!(status.service.0.as_deref(), Some(owner.origin()));
    assert!(
        matches!(
            status.setup,
            BackupSetupState::Committed { unusable, .. }
                if unusable.0 == Some(BackupUnusable::Account)
        ),
        "{:?}",
        status.setup
    );
    let held_back = doctor_at(&endpoint)
        .await
        .checks
        .into_iter()
        .find(|check| check.id() == "backup-production")
        .expect("the producer's check");
    assert_eq!(held_back.status, DoctorStatus::Warning);
    assert!(
        held_back
            .detail()
            .contains("is not the one the backups were set up for"),
        "{}",
        held_back.detail()
    );

    // Setting backups up again at the owner's service records a setup for it.
    let writer = daemon_writer(&host);
    let producer = daemon_producer(&host);
    let made = kr_client::recovery::prepare_setup(&kr_client::recovery::SetupInputs {
        origin: owner.origin(),
        archive_id: archive_two(),
        writer: (writer.key_id(), *writer.public()),
        producer: (producer.key_id(), *producer.public()),
        enabled_at_ms: kr_ipc::now_ms(),
        replace: true,
    })
    .expect("a setup is prepared");
    let result = enable_at(&endpoint, host.environment_id(), &made.params).await;
    assert!(
        matches!(result, BackupEnableResult::Enabled { .. }),
        "{result:?}"
    );
    let row = controller
        .backup()
        .setup()
        .expect("a read")
        .expect("a setup");
    assert_eq!(row.record.origin, owner.origin());
    assert!(
        owner
            .web()
            .bundle(&made.params.bundle_locator.to_string())
            .is_some(),
        "the bundle is at the owner's service"
    );
    assert!(
        managed
            .web()
            .bundle(&made.params.bundle_locator.to_string())
            .is_none(),
        "and not at the managed service"
    );
    assert!(
        owner.web().arrived().iter().all(|request| request
            .token
            .as_deref()
            .is_none_or(|token| token == OWNER_TOKEN)),
        "the service the owner runs was shown only the account it issued"
    );

    // Back to the managed service: the grant for the owner's service is presented to nothing. The
    // first daemon's carrier is still at work on the setup it just recorded, uploading the first
    // generation there, so it is stopped after it has published that generation and ended a pass
    // that began after: what reaches the service after that is the second daemon's.
    let carrier = controller.backup_runtime().expect("a carrier");
    let mut ended = carrier.passes();
    within("the first generation at the owner's service", async {
        while !controller
            .backup()
            .generations()
            .expect("the store reads")
            .iter()
            .any(|record| {
                record.archive_id == archive_two()
                    && record.production == Production::Complete
                    && record.remote == Remote::Published
            })
        {
            ended.changed().await.expect("the carrier is running");
        }
    })
    .await;
    within("the carrier's pass after that", carrier.carry_now()).await;
    serving.abort();
    let _ = serving.await;
    drop(controller);
    let before = owner.web().arrived().len();
    write_document_selecting(&host, Some(managed.origin()), Some(managed.origin()));
    let (controller, _, _serving) = start_daemon(&host, timer).await;
    assert!(
        Arc::ptr_eq(controller.storage_account(), controller.host_account()),
        "managed storage is served by the managed account"
    );
    let mut passes = controller.backup_runtime().expect("a carrier").passes();
    controller.backup().signals().work.notify_one();
    within("a pass of the carrier", async {
        passes.changed().await.expect("the carrier is running");
    })
    .await;
    let after = owner.web().arrived();
    assert_eq!(
        after.len(),
        before,
        "nothing reached the service the owner ran after storage moved off it: {:?}",
        after
            .iter()
            .skip(before)
            .map(|request| (request.path.as_str(), request.token.is_some()))
            .collect::<Vec<_>>()
    );
    assert_eq!(managed.web().requests_to(VOICE_METADATA_PATH), 1);
    assert!(
        managed
            .web()
            .arrived()
            .iter()
            .all(|request| request.token.as_deref() != Some(OWNER_TOKEN)),
        "the managed service received no token from the owner-run service"
    );
}
