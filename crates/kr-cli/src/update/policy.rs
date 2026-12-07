//! `kr host update --policy`: whether this host may switch itself to the releases an update channel
//! publishes.
//!
//! The choice is the `updates` section of the host's configuration document. Turning the policy to
//! `automatic` gives this host the power to change the release it runs without being asked each
//! time, so it is made where a ceremony is held: at an interactive terminal outside every session,
//! where the person reads what it does and types a word that no flag stands for. Turning it to
//! `manual` is a restriction and asks for neither: it takes the whole section out of the document,
//! which also lets the document's level fall to what its other sections need, so a release that
//! predates the section can still edit it after a rollback.
//!
//! This command names a channel and a policy and nothing else. It installs no timer, fetches
//! nothing and changes no release.

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::paths::{EnvironmentPaths, HostPaths};
use kr_protocol::error::ErrorCode;
use kr_protocol::hostinfo::configuration::{self, Change, UpdatePolicy, UpdatesSelection};
use kr_protocol::scalars::Nullable;

use crate::doctor::configuration::{WRITTEN, apply_over, load, refusal, validate};
use crate::error::{CliError, Result};
use crate::output::{Asked, Document, Line, Request};
use crate::resolve;
use crate::stdout_line;

/// The word typed to turn automatic updates on.
const AUTOMATIC_WORD: &str = "automatic";

/// What the command chose.
pub struct Chosen {
    policy: UpdatePolicy,
    source: Option<String>,
    /// The revision the document was written at, or none when it was already as chosen.
    revision: Option<u64>,
}

impl Chosen {
    /// What `--json` says.
    #[must_use]
    pub fn document(&self) -> Document {
        Document::new()
            .with("ok", true)
            .with("policy", self.policy.as_str())
            .with(
                "source",
                self.source
                    .as_deref()
                    .map(|source| Asked::text(Request::Updates, source)),
            )
            .with("changed", self.revision.is_some())
            .with("revision", self.revision)
    }

    /// What is said to a person.
    #[must_use]
    pub fn lines(&self) -> Vec<Line> {
        match (self.policy, &self.source) {
            (UpdatePolicy::Automatic, Some(source)) => vec![stdout_line!(
                "Automatic updates are on. This host may switch itself to the releases {} \
                 publishes. kr host update --policy manual turns them off.",
                Asked::text(Request::Updates, source)
            )],
            _ if self.revision.is_none() => vec![stdout_line!(
                "This host was manual already, and nothing was written."
            )],
            _ => vec![stdout_line!(
                "Automatic updates are off. This host changes release only when a person runs \
                 kr host update."
            )],
        }
    }
}

/// Chooses `policy`, with the channel's address `source` for `automatic`.
///
/// # Errors
///
/// Returns [`CliError::Usage`] for a policy this build does not know, for a source that goes with
/// the other policy or is not a channel address, for a document this build must not rewrite, for a
/// store a package manager filled and on Windows, where nothing of this release runs an automatic
/// update; [`CliError::NotATerminal`] and a refusal with `PERMISSION_DENIED` where the choice is
/// not made at a terminal outside every session; and a refusal with
/// `OWNER_CONFIRMATION_REQUIRED` when the word typed is not the one asked for. Nothing is written
/// in any of these cases.
pub async fn run(paths: &HostPaths, policy: &str, source: Option<&str>) -> Result<Chosen> {
    let policy = UpdatePolicy::from_wire(policy).ok_or_else(|| {
        CliError::Usage(shown!(
            "the value given is not an update policy: choose {}",
            Shown::joined(
                UpdatePolicy::ALL.map(|policy| Shown::said(policy.as_str())),
                " or "
            )
        ))
    })?;
    let environment = resolve::select(paths, None)?;
    match (policy, source) {
        (UpdatePolicy::Manual, None) => manual(&environment.paths),
        (UpdatePolicy::Manual, Some(_)) => Err(CliError::Usage(Shown::said(
            "--source names the channel for --policy automatic, and --policy manual has none",
        ))),
        (UpdatePolicy::Automatic, None) => Err(CliError::Usage(Shown::said(
            "--policy automatic needs the channel's address in --source",
        ))),
        (UpdatePolicy::Automatic, Some(source)) => automatic(&environment.paths, source).await,
    }
}

/// What the document says of the daily read of the update pointer, which a choice of policy leaves
/// as it is.
fn kept_check(
    loaded: &configuration::Loaded,
) -> Nullable<kr_protocol::hostinfo::configuration::UpdateCheck> {
    loaded
        .document
        .as_ref()
        .map_or_else(Nullable::null, |document| document.updates.check)
}

/// Takes the choice of policy and source out of the document, so that the host updates only when
/// told to.
fn manual(paths: &EnvironmentPaths) -> Result<Chosen> {
    let loaded = load(paths);
    configuration::editable(&loaded).map_err(|refused| refusal(&refused))?;
    let chosen = loaded.document.as_ref().is_some_and(|document| {
        document.updates.policy.is_present() || document.updates.source.is_present()
    });
    if !chosen {
        return Ok(Chosen {
            policy: UpdatePolicy::Manual,
            source: None,
            revision: None,
        });
    }
    // The daily read of the update pointer is its own choice, and stays as it was.
    let change = Change::Updates(UpdatesSelection {
        check: kept_check(&loaded),
        ..UpdatesSelection::default()
    });
    validate(paths, &change)?;
    let writers = crate::barrier::hold_for_configuration(paths)?;
    let permit = crate::barrier::permit(&writers, &WRITTEN)?;
    let revision = apply_over(paths, &change, &permit, Some(&loaded))?;
    Ok(Chosen {
        policy: UpdatePolicy::Manual,
        source: None,
        revision: Some(revision),
    })
}

/// Chooses automatic updates from `source`, after the person has read what that does and typed the
/// word.
async fn automatic(paths: &EnvironmentPaths, source: &str) -> Result<Chosen> {
    if cfg!(windows) {
        return Err(CliError::Usage(Shown::said(
            "automatic updates are not available on Windows in this release; kr host update \
             --archive <file> updates this host",
        )));
    }
    let loaded = load(paths);
    configuration::editable(&loaded).map_err(|refused| refusal(&refused))?;
    let change = Change::Updates(UpdatesSelection {
        policy: Nullable::some(UpdatePolicy::Automatic),
        source: Nullable::some(source.to_owned()),
        check: kept_check(&loaded),
    });
    // Refused before the person is asked for anything: a source that is not a channel address is
    // named, and nothing is written.
    validate(paths, &change)?;
    crate::pair::guard(
        &crate::build_id(),
        "automatic updates are turned on at a terminal outside every session, where the word can \
         be typed only by a person",
    )
    .await?;
    let (store, _) = super::this_release_store()?;
    if super::installer(&store)?.is_some() {
        return Err(CliError::Usage(shown!(
            "a package manager installed this host's releases, as {} records, and it updates \
             them: automatic updates of kr would work against it",
            Shown::root(&store.root().join("installer"))
        )));
    }
    let mut terminal = crate::pair::Terminal::open()?;
    for line in summary(source) {
        terminal.say(&line)?;
    }
    let typed = terminal.ask(&stdout_line!(
        "Type {} to turn automatic updates on: ",
        AUTOMATIC_WORD
    ))?;
    if typed.trim() != AUTOMATIC_WORD {
        return Err(CliError::refused_in_its_own_words(
            ErrorCode::OwnerConfirmationRequired,
            Shown::said("that is not what the question asked for, so nothing was changed"),
        ));
    }
    let writers = crate::barrier::hold_for_configuration(paths)?;
    let permit = crate::barrier::permit(&writers, &WRITTEN)?;
    // Over the document the person read about: one that moved while they typed is another document.
    let revision = apply_over(paths, &change, &permit, Some(&loaded))?;
    Ok(Chosen {
        policy: UpdatePolicy::Automatic,
        source: Some(source.to_owned()),
        revision: Some(revision),
    })
}

/// What the person reads before they type the word.
fn summary(source: &str) -> Vec<Line> {
    vec![
        stdout_line!(
            "Automatic updates let this host switch itself to the releases {} publishes, without \
             asking you each time.",
            Asked::text(Request::Updates, source)
        ),
        stdout_line!(
            "A release is switched to only if the root this host already holds signs it, it is \
             for this platform, it keeps every public major this host accepts now, and it is \
             above any release this host rolled back from; an explicit rollback holds the release \
             it left. A switch restarts this host's control daemon, and a new session is refused \
             while it does. The release before stays for kr host rollback, where its stores \
             permit it. On macOS the system asks again for the permissions a program holds, once \
             for each release."
        ),
        stdout_line!(
            "This command only records the choice. It installs no timer: nothing updates this \
             host by itself until you, or a scheduler of your own, runs kr host update \
             --automatic. Typing the word guards against an accident, and not against other code \
             that runs as the same account."
        ),
        stdout_line!("kr host update --policy manual takes the choice back."),
    ]
}
