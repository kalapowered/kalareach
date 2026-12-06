//! The wait a restored policy puts on every remote grant, until the person at this machine ends it.
//!
//! The record of the restore is a store of its own ([`crate::grants::restored`]); this is the
//! daemon's half. The wait is the policy's flag and a bit of the word every remote grant reads,
//! raised and lowered together ([`Controller::put_a_feed_refusal`]). One lock covers a change of the
//! wait and of the record: the first finding that the feed is ahead raises both, the confirmation
//! lowers both, and the order of the two is the order they take it in, so a confirmation that
//! passed its check cannot remove the record a finding has just relied on.
//!
//! The lock is taken before the registry's guard, in the order restored, registry, policy, table.

use kr_protocol::envelope::ParamsValue;
use kr_protocol::hostinfo::{DoctorCheck, DoctorStatus};
use kr_protocol::organisation::HostPolicyConfirmResult;

use super::Controller;
use crate::authority::AdmittedMutation;
use crate::error::{ControllerError, Result};
use crate::grants::RemoteRefusal;
use crate::grants::restored::{self, Found, Kept, Owed, Target};

/// What a host that reads an authority feed owes a confirmation, up to what this check says of it.
macro_rules! feed_note_owed {
    () => {
        "A host that reads an authority feed refuses the confirmation until a scan of this run has \
         read the feed through and written what it owes, so that a \
         device an owner revoked through the feed since the copy is not served by a confirmation \
         made earlier; this check says when that is still owed"
    };
}

/// What a person does about a confirmation that waits for a host that cannot reach its feed.
macro_rules! feed_note_rest {
    () => {
        "Where a request waits for this host to decide who may manage it, because its \
         clock lost its continuity, reboot the machine, which ends that, so that the host judges \
         the request again. A host that cannot reach its feed is confirmed by taking \
         `authority.origin` out of the configuration document and starting the daemon again, once \
         no device or share this host's list names is live, at this cost: the host then reads no \
         feed, so it serves every device an owner revoked through the feed since the copy that \
         the list does not name until the person has revoked it at this machine, and learns no \
         remote revocation while it reads none; revoke those devices at this machine first. "
    };
}

/// What a host that reads an authority feed owes a confirmation, said once for the remedies of a
/// host whose scans read it.
macro_rules! feed_note {
    () => {
        concat!(
            feed_note_owed!(),
            ", and the host asks its feed again by itself. ",
            feed_note_rest!()
        )
    };
}

/// As [`feed_note`], for a host whose route to its services is closed: no scan reads its feed in
/// this run, so it does not ask again by itself.
macro_rules! feed_note_closed_route {
    () => {
        concat!(
            feed_note_owed!(),
            ". This host's route is closed, so no scan reads its feed in this run: it asks its \
             feed only after it starts again with the route open. ",
            feed_note_rest!()
        )
    };
}

/// As [`feed_note`], for a host that started over a configuration document it could not use: it
/// does not know which feed to read, so no scan reads one in this run.
macro_rules! feed_note_unknown_feed {
    () => {
        concat!(
            feed_note_owed!(),
            ". This host does not know which feed to read, so no scan reads one in this run: it \
             asks its feed only after it starts again over a configuration document it can use. ",
            feed_note_rest!()
        )
    };
}

/// The owner's other ways to end a restored policy's refusals, said once for both remedies.
macro_rules! exclusive_note {
    () => {
        "Ending exclusive organisation management takes an owner device's confirmation, which \
         this wait refuses, or the terminal's when no owner device is left whose grant could \
         confirm, which the wait does not change. A host that is exclusively \
         organisation-managed cannot withdraw its last enrolment until exclusive management has \
         ended, so on such a host end it first where the terminal can, and otherwise confirm \
         first."
    };
}

/// What a person who finds the host refusing remote access for a restored policy does.
const WAITS_REMEDY: &str = concat!(
    "Read what this host holds with `kr organisation list`, and end what you do not want in \
     force with `kr organisation withdraw`, `kr device revoke` and `kr share revoke`, which need \
     no confirmation and work while this stands. Then run `kr host policy --confirm` at this \
     machine. Until then no remote device is served, owner devices included, and the person at \
     this machine is not refused. The policy is the restored one: confirming changes none of it. ",
    feed_note!(),
    exclusive_note!()
);

/// As [`WAITS_REMEDY`], for a record of the restore that cannot be read.
const UNREADABLE_REMEDY: &str = concat!(
    "Read what this host holds with `kr organisation list`, and end what you do not want in \
     force with `kr organisation withdraw`, `kr device revoke` and `kr share revoke`, which need \
     no confirmation and work while this stands. Then run `kr host policy --confirm` at this \
     machine, which removes the record that cannot be read. The list of what the wait owes was in \
     it and is lost: read `kr device list` and `kr share list` against what the owners of the \
     feed intended, and revoke what they did not. Until then no remote device is served, owner \
     devices included, and `kr host update` to a release that lists the record's store is \
     refused when the update check cannot read the record either. ",
    feed_note!(),
    exclusive_note!()
);

/// As [`WAITS_REMEDY`], for a list that names every live owner device: revoking them all would leave
/// no way to pair another, so the way that keeps one goes through the record's file.
const OWNER_ROUTE_REMEDY: &str = concat!(
    "The devices and shares this check names are every owner device of this host and what else \
     the authority feed's requests name. Revoke every other one at this machine with `kr device \
     revoke` and `kr share revoke`, which need no confirmation and work while this stands. Do not \
     revoke the last owner device: pairing waits for an owner device's confirmation, which this \
     wait refuses, and the terminal confirms nothing on an owned host. To keep it, stop the \
     daemon; remove the file `restored-policy.cbor` beside the registry database in this host's \
     state directory (the refusal of `kr host policy --confirm` names its full path), after \
     which this host waits for nothing and checks nothing else on its list; start the daemon; \
     pair a new owner device with the kept owner device's confirmation; and revoke the kept owner \
     device if it must go. If a withdrawal this host cannot verify also refuses remote grants, \
     take `authority.origin` out of the configuration document before the daemon starts, and set \
     it back only once the new owner device is paired and everything the withdrawal names is \
     revoked, the kept owner device included: until then the refusal rises again at every scan \
     that reads the withdrawal. If this host bounds offline validity, finish this inside the \
     bound: once it ends, the host refuses every remote request under a personal grant, an owner \
     device's included. ",
    feed_note!(),
    exclusive_note!()
);

/// As [`WAITS_REMEDY`], for a list that names every live owner device and is full: the scan has read
/// the feed to its end and the host has caught up, and what is left is to revoke other targets,
/// keeping one owner device, until the list has room for the rest.
const FULL_OWNER_REMEDY: &str = concat!(
    "The devices and shares this check names are every owner device of this host and what else the \
     authority feed's requests name, and the list this host keeps is full, so more is owed than it \
     names. Do not revoke every owner device, and do not remove the file `restored-policy.cbor` \
     yet. Revoke the other devices and shares at this machine with `kr device revoke` and `kr \
     share revoke`, which need no confirmation and work while this stands, keeping one owner \
     device: read `kr device list` and `kr share list` for what this host holds, and revoke each \
     one that the owners of the feed did not mean to keep. This host asks its feed again by \
     itself, and as the revoked targets make room it finds the rest. Once the list is no longer \
     full, this check gives the steps that keep the owner device, and the refusal of `kr host \
     policy --confirm` gives the record's full path. ",
    feed_note!(),
    exclusive_note!()
);

/// What a person who finds the restored-policy check while the host is still catching up with its
/// feed does. The steps that remove the record come after the catch-up: removed before it, the
/// record is written again at the next start.
const BEHIND_REMEDY: &str = "This host catches up with its authority feed by itself and asks again. If it stays like \
     this, read the feed check of `kr doctor`, which tells the causes apart: a page of the feed \
     that cannot be reached, a request the feed refused, or a write this host cannot make. For \
     a write, the registry may not take it, or the record of the restore may not be writable: \
     check that the disk of the state directory has room, that the daemon may write there, and \
     the permissions of its files. Do not remove the file `restored-policy.cbor` beside the \
     registry database before the host has caught up: the next start finds the restore again \
     and writes a new record. Once it has caught up, this check names what to revoke at this \
     machine and gives the steps that end the wait, and the refusal of `kr host policy \
     --confirm` gives the record's full path. Until then no remote device is served, owner \
     devices included, and the person at this machine is not refused. ";

/// The steps shared by the remedies for a host that has read no authority feed in this run.
macro_rules! unread_feed_steps {
    () => {
        "Until then revoke at this machine what you do not want served, with `kr organisation \
         withdraw`, `kr device revoke` and `kr share revoke`, which need no confirmation and work \
         while this stands, but do not revoke every owner device. Do not remove the file \
         `restored-policy.cbor` beside the registry database: a record removed before this host \
         has read its feed through ends the wait at the next start, and a host that cannot then \
         reach its feed serves every device an owner revoked through the feed since the copy that \
         its list does not name. Once the host has read its feed through, this check names what \
         to revoke and gives the steps that end the wait, and the refusal of `kr host policy \
         --confirm` gives the record's full path. Until then no remote device is served, owner \
         devices included, and the person at this machine is not refused. "
    };
}

/// As [`WAITS_REMEDY`], for a host whose route to its services is closed: no scan can read its
/// authority feed in this run.
const CLOSED_ROUTE_REMEDY: &str = concat!(
    "This host's route to its services is closed, so no scan can read its authority feed in this \
     run. Follow the remedy of the configuration-proxy check and run `kr host stop`; the daemon \
     asks its feed by itself once its route is open. ",
    unread_feed_steps!(),
    feed_note_closed_route!(),
    exclusive_note!()
);

/// As [`WAITS_REMEDY`], for a host that started over a configuration document it could not use:
/// it does not know which authority feed to read.
const UNKNOWN_FEED_REMEDY: &str = concat!(
    "This host started over a configuration document it could not use, so it does not know which \
     authority feed it should read and has read none in this run. Put the configuration document \
     right (the check of that document says how) and run `kr host stop`; the daemon reads the \
     document again and, where it names an authority feed, asks it by itself. ",
    unread_feed_steps!(),
    feed_note_unknown_feed!(),
    exclusive_note!()
);

/// How many devices a refusal or the doctor names.
const MOST_NAMED: usize = 8;

/// What a confirmation still waits for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Owing {
    /// No scan of this run has read the feed through and written what it owes.
    AScanThrough,
    /// Devices or grants the requests the feed holds name are live here.
    Targets(OwedNow),
    /// The host declares an authority feed, or may declare one, and no scan can read it in this
    /// run.
    FeedNotRead(FeedUnread),
}

/// Why this run has read no authority feed and reads none.
#[derive(Clone, Debug, PartialEq, Eq)]
enum FeedUnread {
    /// The document names a feed, and the route to its services is closed for this reason.
    ClosedRoute(crate::service::net::platform_proxy::Closed),
    /// The document could not be used, so which feed to read is not known.
    NotKnown,
}

/// The targets a restored policy's wait owes that are live now.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OwedNow {
    /// The live targets, sorted.
    named: Vec<Target>,
    /// Whether the list reached its cap or the scan met more than it holds: more may be owed than
    /// `named` says.
    full: bool,
    /// Whether every live owner device of this host is among them (named, or by its pairing
    /// grant), so that revoking what is named would leave no way to pair another owner device.
    every_owner: bool,
    /// Whether the host may still be behind its feed: it is, or it reads a feed that no scan of
    /// this run has read through, so that a restart has not yet compared the registry with it. The
    /// steps that remove the record are not given then, since a host that starts below its feed
    /// finds the restore again and writes a new record.
    catching_up: bool,
    /// Whether a scan of this run has read the feed to its end and the host has caught up, and the
    /// cap kept an entry out of the list: what is left is to make room by revoking targets, not to
    /// wait for the host.
    making_room: bool,
    /// Why no feed has been read, when none can be in this run.
    feed_unread: Option<FeedUnread>,
}

impl FeedUnread {
    /// What this host did not do, in the words a refusal and the check use for it.
    fn why_none_was_read(&self) -> String {
        match self {
            Self::ClosedRoute(closed) => format!(
                "this host's route to its services is closed ({}), so it has read no \
                 authority feed in this run",
                closed.sentence()
            ),
            Self::NotKnown => "this host started over a configuration document it could not use, \
                               so it has read no authority feed in this run"
                .to_owned(),
        }
    }

    /// What the person does about it.
    const fn the_way_out(&self) -> &'static str {
        match self {
            Self::ClosedRoute(_) => "open the route and start again",
            Self::NotKnown => "put the document right and start again",
        }
    }

    /// What a confirmation that these revocations leave refused waits for, in the words of the
    /// refusal: no scan of this run reads a feed, so it waits for the start after the cause is put
    /// right.
    const fn what_a_confirmation_waits_for(&self) -> &'static str {
        match self {
            Self::ClosedRoute(_) => {
                "this host has started again with its route open and a scan of that run has read \
                 the feed"
            }
            Self::NotKnown => {
                "this host has started again over a configuration document it can use and a scan \
                 of that run has read the feed"
            }
        }
    }

    /// Appends the clause of the check that says a confirmation is refused for it.
    fn the_check_says(
        &self,
        detail: kr_protocol::hostinfo::export::Sentence,
    ) -> kr_protocol::hostinfo::export::Sentence {
        match self {
            Self::ClosedRoute(closed) => closed
                .said_in(detail.stated(
                    "; a confirmation is refused while this host's route to its services is \
                     closed (",
                ))
                .stated(
                    "), because its authority feed cannot be read until it starts again with a \
                     setting it can use, and a device an owner revoked through the feed since the \
                     copy would be served once the wait ends",
                ),
            Self::NotKnown => detail.stated(
                "; a confirmation is refused while this host runs over a configuration document \
                 it could not use, because it does not know which authority feed to read, and a \
                 device an owner revoked through the feed since the copy would be served once \
                 the wait ends",
            ),
        }
    }

    /// The clause of the check that says when the steps that keep an owner device are given, for a
    /// list that names every owner device: no scan reads a feed in this run, so the steps wait for
    /// the start after the cause is put right.
    const fn the_steps_that_keep_one_are_given(&self) -> &'static str {
        match self {
            Self::ClosedRoute(_) => {
                "; these are every owner device of this host, so do not revoke all of them: the \
                 steps that keep one are given once this host has started again with its route \
                 open, a scan of that run has read the authority feed through and the host has \
                 caught up with it"
            }
            Self::NotKnown => {
                "; these are every owner device of this host, so do not revoke all of them: the \
                 steps that keep one are given once this host has started again over a \
                 configuration document it can use, a scan of that run has read the authority \
                 feed through and the host has caught up with it"
            }
        }
    }

    /// The clause of the refusal that says when the steps that keep an owner device are given, for
    /// a list that names every owner device: no scan reads a feed in this run, so the steps wait
    /// for the start after the cause is put right.
    const fn when_the_steps_that_keep_an_owner_are_given(&self) -> &'static str {
        match self {
            Self::ClosedRoute(_) => {
                "the steps that keep an owner device are given once this host has started again \
                 with its route open, a scan of that run has read the authority feed through and \
                 the host has caught up with it"
            }
            Self::NotKnown => {
                "the steps that keep an owner device are given once this host has started again \
                 over a configuration document it can use, a scan of that run has read the \
                 authority feed through and the host has caught up with it"
            }
        }
    }

    /// The remedy of the check for it.
    const fn the_remedy(&self) -> &'static str {
        match self {
            Self::ClosedRoute(_) => CLOSED_ROUTE_REMEDY,
            Self::NotKnown => UNKNOWN_FEED_REMEDY,
        }
    }
}

/// Names a target in a refusal.
fn named(target: &Target) -> String {
    match target {
        Target::Device(device) => format!("device {device}"),
        Target::Grant(grant) => format!("share {grant}"),
    }
}

/// The steps that keep an owner device when the list names every live owner device. `file` is the
/// record of the restore, which the person removes by hand.
fn the_way_that_keeps_an_owner(file: &std::path::Path) -> String {
    format!(
        "these are every owner device of this host, so revoking all of them would leave no way to \
         pair another owner device (pairing waits for an owner device's confirmation, which this \
         wait refuses): revoke every other device and share named above; stop the daemon; remove \
         the record of the restore by hand, the file {}, after which this host waits for \
         nothing and checks nothing else on its list; start the daemon; pair a new owner device \
         with the kept owner device's confirmation; revoke the kept owner device if it must go. If \
         `kr doctor` also says that a withdrawal this host cannot verify refuses remote grants, \
         take `authority.origin` out of the configuration document before the daemon starts, and \
         set it back only once the new owner device is paired and everything the withdrawal names \
         is revoked, the kept owner device included (until then the refusal rises again at every \
         scan that reads the withdrawal); if this host bounds offline validity, finish this inside \
         the bound, because once it ends the host refuses every remote request under a personal \
         grant, an owner device's included",
        file.display()
    )
}

/// The words of the refusal of a confirmation while the host is still catching up with its feed.
/// `file` is the record of the restore, which a catch-up that cannot write it never ends.
fn the_refusal_while_behind(file: &std::path::Path) -> String {
    format!(
        "this host is still catching up with its authority feed, so the policy it holds is not \
         yet the one it will hold; confirm it once the host has caught up. The catch-up goes on \
         by itself and stops while a page of the feed cannot be reached, the feed refuses a \
         request, or a write fails (the registry cannot take it, or the record of the restore, \
         {}, cannot be written): `kr doctor` tells these apart. Do not remove that record before \
         the host has caught up: the next start finds the restore again and writes a new one",
        file.display()
    )
}

/// The words of the refusal of a confirmation while the wait owes something.
fn the_refusal_while_the_wait_is_owed(
    owing: &Owing,
    file: &std::path::Path,
    list_lost: bool,
) -> String {
    let cost = "taking `authority.origin` out of the configuration document and starting the \
                daemon again confirms a host that cannot reach its feed once no device or share \
                its list names is live, at this cost: the host then reads no feed, so it serves \
                every device an owner revoked through the feed since the copy that the list does \
                not name until the person has revoked it at this machine with `kr device \
                revoke`, and it learns no remote revocation while it reads none; revoke those \
                devices first";
    let lost = if list_lost {
        "; the record of the restore cannot be read, so the list of what the wait owes is lost: \
         read `kr device list` and `kr share list` against what the owners of the feed intended"
    } else {
        ""
    };
    let said = match owing {
        Owing::AScanThrough => format!(
            "this host reads an authority feed, and no scan of this run has read it through and \
             written what it owes, so a device an owner revoked through the feed since the \
             copy may be live in the registry and would be served once the wait ends; ask again \
             when `kr doctor` no longer says that a confirmation is refused until a scan has, for \
             the host asks its feed again by itself; {cost}"
        ),
        Owing::FeedNotRead(FeedUnread::ClosedRoute(closed)) => format!(
            "this host's configuration selects an authority feed, and this host's route to its \
             services is closed ({}), so no scan has read the feed and none will until it \
             starts again with a setting it can use; a device an owner revoked through the feed \
             since the copy may be live in the registry and would be served once the wait ends; \
             open the route and start again, then ask when `kr doctor` no longer says that a \
             confirmation is refused until a scan has; {cost}",
            closed.sentence()
        ),
        Owing::FeedNotRead(FeedUnread::NotKnown) => "this host started over a configuration \
             document it could not use, so it does not know which authority feed it should read, \
             and no scan has read one; a device an owner revoked through the feed since the copy \
             may be live in the registry and would be served once the wait ends; put the document \
             right and start again, then ask when `kr doctor` no longer says that a confirmation \
             is refused until a scan has"
            .to_owned(),
        Owing::Targets(owed) => {
            let names = owed
                .named
                .iter()
                .take(MOST_NAMED)
                .map(named)
                .collect::<Vec<_>>()
                .join(", ");
            let more = owed.named.len().saturating_sub(MOST_NAMED);
            let more = if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            };
            let mut said = format!(
                "this host owes {names}{more}: requests its authority feed holds or held name them, \
                 this host has not carried those out or set them aside on what a restore cannot \
                 change, and they are live in the registry, so ending the wait would serve them \
                 again; revoke each at this machine, with `kr device revoke` for a device and \
                 `kr share revoke` for a share, which need no confirmation and work while the \
                 wait stands, and confirm again"
            );
            if owed.full && owed.feed_unread.is_some() {
                said.push_str(
                    "; the list this host keeps is full, so more may be owed than it names: \
                     revoke these, open the route (or put the document right) and start again, \
                     and a host that reads its feed asks it again by itself and finds the rest",
                );
            } else if owed.full {
                said.push_str(
                    "; the list this host keeps is full, so more may be owed than it names: once \
                     these are revoked a host that reads its feed asks it again by itself and finds \
                     the rest",
                );
            }
            if let Some(cause) = &owed.feed_unread {
                if owed.every_owner {
                    let way = cause.the_way_out();
                    let (first, rest) = way.split_at(1);
                    said.push_str(&format!(
                        "; these are every owner device of this host, so do not revoke all of \
                         them, and do not remove the record of the restore yet: {}, and a record \
                         removed before it has read the feed through ends the wait at the next \
                         start, after which a host that cannot reach its feed serves every device \
                         an owner revoked through it. {}{rest}; {}",
                        cause.why_none_was_read(),
                        first.to_uppercase(),
                        cause.when_the_steps_that_keep_an_owner_are_given()
                    ));
                } else {
                    said.push_str(&format!(
                        "; {}, so a confirmation is still refused once these are revoked, until \
                         {}: {}",
                        cause.why_none_was_read(),
                        cause.what_a_confirmation_waits_for(),
                        cause.the_way_out()
                    ));
                }
            } else if owed.every_owner && owed.catching_up {
                said.push_str(
                    "; these are every owner device of this host, so do not revoke all of them, \
                     and do not remove the record of the restore yet: this host has not caught \
                     up with its authority feed, and a record removed before it has is written \
                     again at the next start. The steps that keep an owner device are given \
                     once it has caught up",
                );
            } else if owed.every_owner && owed.making_room {
                said.push_str(
                    "; these are every owner device of this host, so do not revoke all of them, \
                     and do not remove the record of the restore yet: revoke the other devices \
                     and shares at this machine, keeping one owner device (`kr device list` and \
                     `kr share list` show what this host holds), and this host, which asks its \
                     feed again by itself, finds the rest as the revoked ones make room. The \
                     steps that keep that owner device are given once the list is no longer full",
                );
            } else if owed.every_owner {
                said.push_str("; ");
                said.push_str(&the_way_that_keeps_an_owner(file));
            }
            said
        }
    };
    format!("{said}{lost}")
}

/// What a write to the list of what a restored policy's wait owes came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwedWrite {
    /// The list stands as the change makes it, written or already so. `full` says that the cap
    /// kept an entry out.
    Kept {
        /// Whether the cap kept an entry out.
        full: bool,
        /// The targets of the change's origin that the list did not hold before and holds now.
        added: Vec<Target>,
    },
    /// No wait stands: nothing is written, so a scan that ends after a confirmation cannot bring
    /// the wait back at the next start.
    NotWaiting,
    /// The record could not be read at the start and is not written over: what the run owes stays
    /// in memory, where a confirmation reads it.
    NoRecord,
}

impl Controller {
    /// What a start does about the record of a restore: reads it, decides whether the host waits,
    /// and keeps the record of the row it holds when it has to. Returns whether the host waits.
    ///
    /// `held` is the row this host holds, none when the registry has no policy row and the mirror
    /// holds none either. `mirror_unreadable` says the mirror was there and could not be read.
    ///
    /// # Errors
    ///
    /// Returns an error when the mirror cannot be read and the record naming the row read cannot
    /// be written: the start stops there, since going on would replace the mirror and lose the
    /// only evidence of what it held.
    pub(super) fn wait_for_a_restored_policy(
        kept: &mut Kept,
        held: Option<&crate::grants::StoredPolicy>,
        mirror_unreadable: bool,
        now_ms: u64,
    ) -> Result<bool> {
        let found = restored::read(kept.file());
        let Some(held) = held else {
            // A record of a restore describes a row, and there is none to describe.
            if !matches!(found, Found::Missing)
                && let Err(error) = kept.lift()
            {
                eprintln!(
                    "kr-controller: could not remove the record of a restored policy that \
                     describes no policy: {error}"
                );
            }
            return Ok(false);
        };
        let subject = restored::subject_of(held);
        if mirror_unreadable {
            // The mirror is what a restored registry would have been compared with. Its record
            // comes first, then the start replaces the mirror with a copy of the row it holds.
            match found {
                Found::Record(record) => kept.adopt(record),
                Found::Unreadable(_) => kept.found_unreadable(),
                Found::Missing => {}
            }
            kept.ensure(subject, now_ms)?;
            eprintln!(
                "kr-controller: the copy of this host's policy could not be read, so a registry \
                 put back to an earlier state could not be noticed; the host waits for the \
                 person at this machine to confirm the policy it holds"
            );
            return Ok(true);
        }
        match found {
            Found::Missing => Ok(false),
            Found::Unreadable(why) => {
                kept.found_unreadable();
                eprintln!(
                    "kr-controller: the record that this host's policy was found restored cannot \
                     be read, so the host waits for the person at this machine to confirm the \
                     policy it holds: {why}"
                );
                Ok(true)
            }
            Found::Record(record) => {
                let stale = record.subject != subject;
                kept.adopt(record);
                if stale {
                    eprintln!(
                        "kr-controller: the policy this host holds is not the one it found \
                         restored, and nobody has confirmed it, so the host waits for the person \
                         at this machine"
                    );
                    if let Err(error) = kept.ensure(subject, now_ms) {
                        eprintln!(
                            "kr-controller: could not write the record of the policy this host \
                             holds: {error}"
                        );
                    }
                }
                Ok(true)
            }
        }
    }

    /// Whether this host waits for the person at this machine to confirm the policy it holds.
    #[must_use]
    pub fn restored_policy_waits(&self) -> bool {
        self.policy().restored_policy_waits()
    }

    /// Writes down that the policy this host holds was found restored, and raises the wait.
    ///
    /// Called when the feed is first found ahead of the registry, before anything is carried out
    /// again and before the registry is raised: once it has moved, the comparison finds nothing.
    /// A record already durable for this row costs no write. Nothing is raised until the record is
    /// durable, and the wait it raises stays when the host has caught up.
    ///
    /// # Errors
    ///
    /// Returns the write's error. The pass stops, nothing is carried out and the registry does not
    /// move, so the next pass finds the feed ahead again and writes again.
    pub(crate) async fn find_the_policy_restored(&self) -> Result<()> {
        let mut kept = self.restored_policy.lock().await;
        kept.ensure(
            restored::subject_of(&self.policy().snapshot()),
            self.wall_now_ms(),
        )?;
        self.move_a_feed_refusal(
            RemoteRefusal::RESTORED_POLICY_WAITS,
            true,
            crate::grants::HostPolicy::restored_policy_waits,
            crate::grants::HostPolicy::set_restored_policy_waits,
        )
        .await;
        Ok(())
    }

    /// Makes sure the record names the row this host holds now, as the catch-up begins: carrying
    /// out the feed's withdrawals again can unbind a member device and so change the row.
    ///
    /// # Errors
    ///
    /// Returns the write's error; the catch-up does not begin.
    pub(crate) async fn keep_the_record_of_the_policy_held(&self) -> Result<()> {
        let mut kept = self.restored_policy.lock().await;
        if !self.policy().restored_policy_waits() {
            return Ok(());
        }
        kept.ensure(
            restored::subject_of(&self.policy().snapshot()),
            self.wall_now_ms(),
        )
    }

    /// Changes the list of what the wait owes: adds the targets of `origin`'s requests that `add`
    /// names and takes out those `clear` names whose targets are live, in one write through the
    /// durable gate. An entry whose target is no longer live stays, since a registry put back again
    /// can bring the target back, and yields its place only when the list is full. The record's
    /// lock is taken here, so a write and a confirmation wait for each other, and nothing is
    /// written once no wait stands.
    ///
    /// # Errors
    ///
    /// Returns the write's error. The list is then as it was and the caller owes the targets from
    /// memory.
    pub async fn keep_what_is_owed(
        &self,
        origin: &str,
        add: &[Target],
        clear: &[Target],
    ) -> Result<OwedWrite> {
        self.keep_the_list(origin, add, clear, || self.target_liveness())
            .await
    }

    /// [`Self::keep_what_is_owed`] with the test of liveness made when the lock is held, so the
    /// registry is read after the wait for the lock and not before it.
    async fn keep_the_list<L: Fn(&Target) -> bool>(
        &self,
        origin: &str,
        add: &[Target],
        clear: &[Target],
        liveness: impl FnOnce() -> L,
    ) -> Result<OwedWrite> {
        let mut kept = self.restored_policy.lock().await;
        if !self.policy().restored_policy_waits() {
            return Ok(OwedWrite::NotWaiting);
        }
        if kept.known().is_none() {
            return Ok(OwedWrite::NoRecord);
        }
        let origin = restored::origin_digest(origin);
        let change = restored::Change { origin, add, clear };
        let held = |kept: &Kept| -> Vec<Target> {
            kept.known().map_or_else(Vec::new, |known| {
                known
                    .owed
                    .iter()
                    .filter(|entry| entry.origin == origin)
                    .map(|entry| entry.target)
                    .collect()
            })
        };
        let before = held(&kept);
        let full = kept.keep(&change, liveness())?;
        let added = held(&kept)
            .into_iter()
            .filter(|target| !before.contains(target))
            .collect();
        Ok(OwedWrite::Kept { full, added })
    }

    /// Lowers the most the list of what is owed holds, for a suite that fills it.
    #[cfg(feature = "testing")]
    pub async fn limit_the_owed_list_to(&self, most: usize) {
        self.restored_policy.lock().await.limit_the_list_to(most);
    }

    /// The test of whether a target is live, made from the registry as it stands when this is
    /// called. A device is live while the directory holds it unrevoked; a grant, while an
    /// unrevoked device holds it as its pairing grant or the grant store holds it unrevoked. A
    /// registry that cannot be read shows every target live, and a target the registry does not
    /// hold is not live now.
    pub fn target_liveness(&self) -> impl Fn(&Target) -> bool + '_ {
        let held = self.devices.devices();
        move |target| {
            let Ok(held) = &held else {
                return true;
            };
            match target {
                Target::Device(id) => held
                    .iter()
                    .any(|record| record.device_id == *id && record.revoked_at_ms.is_none()),
                Target::Grant(id) => {
                    held.iter().any(|record| {
                        record.grant.grant_id == *id && record.revoked_at_ms.is_none()
                    }) || match self.sharing.grants().record(*id) {
                        Ok(record) => record.is_some_and(|record| record.revoked_at_ms.is_none()),
                        Err(_) => true,
                    }
                }
            }
        }
    }

    /// `host.policy.confirm`: the person at this machine confirms the policy this host holds,
    /// which ends the wait. Nothing about the policy changes.
    ///
    /// The admission the call was accepted under is asked again where the record is removed, under
    /// the record's lock and the registry's guard, in the order every service takes them: the call
    /// can wait for the lock behind a finding, which waits for the writes to the pairing records
    /// that were under way, and the registration or the deadline can lapse meanwhile.
    ///
    /// # Errors
    ///
    /// Returns a refusal while the host is still catching up with its feed, since the policy is
    /// not yet the one it will hold, and while a host that reads a feed has had no scan in this run
    /// that read it through and wrote what it owes: a registry restored from an earlier state
    /// serves the devices an owner revoked through the feed after the copy until a scan has found
    /// them, and a confirmation would end the refusal that holds them back. It returns the way the admission lapsed when it did, and an error when the
    /// record cannot be removed: the wait stands then.
    pub(super) async fn confirm_the_restored_policy(
        &self,
        carried: AdmittedMutation,
    ) -> Result<ParamsValue> {
        let lifted = {
            let mut kept = self.restored_policy.lock().await;
            if self.policy().behind_its_feed() {
                return Err(ControllerError::PermissionDenied {
                    detail: the_refusal_while_behind(kept.file()),
                });
            } else if !self.policy().restored_policy_waits() {
                false
            } else if let Some(owing) = self.what_the_confirmation_waits_for(
                kept.known().map_or(&[], |known| known.owed.as_slice()),
                kept.most(),
            ) {
                return Err(ControllerError::PermissionDenied {
                    detail: the_refusal_while_the_wait_is_owed(
                        &owing,
                        kept.file(),
                        kept.is_unreadable(),
                    ),
                });
            } else {
                {
                    let registry = self.registry.lock().await;
                    self.check_admission(&registry, &carried)?;
                    kept.lift()?;
                }
                self.move_a_feed_refusal(
                    RemoteRefusal::RESTORED_POLICY_WAITS,
                    false,
                    crate::grants::HostPolicy::restored_policy_waits,
                    crate::grants::HostPolicy::set_restored_policy_waits,
                )
                .await;
                true
            }
        };
        if lifted {
            eprintln!(
                "kr-controller: the person at this machine confirmed the policy this host holds, \
                 which it had found restored from an earlier state"
            );
        }
        ParamsValue::from_typed(&HostPolicyConfirmResult { lifted })
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))
    }

    /// What a confirmation still waits for, given the list the record holds: the devices and
    /// grants the wait owes that are live now, from the record and from what the scan in hand owes
    /// and has not written; else, on a host that reads a feed that has not removed it, a scan of
    /// this run that reads the feed through. None when nothing is owed.
    fn what_the_confirmation_waits_for(&self, held: &[Owed], most: usize) -> Option<Owing> {
        if let Some(owed) = self.what_is_owed_now(held, most) {
            return Some(Owing::Targets(owed));
        }
        if let Some(cause) = self.feed_unread() {
            return Some(Owing::FeedNotRead(cause));
        }
        let feed = self.feed_runtime()?;
        (!feed.has_read_the_feed_through()).then_some(Owing::AScanThrough)
    }

    /// Why no scan reads a feed in this run, when this host cannot read one that its document may
    /// select, and none when a runtime reads it, the feed removed this host, or the document
    /// declares none. Read from what the document declared, and never from what is served, so that
    /// a host that does not run its feed is not taken for a host that has none to wait for.
    fn feed_unread(&self) -> Option<FeedUnread> {
        if self.feed_runtime().is_some() {
            return None;
        }
        if self.started.unusable.is_some() {
            return Some(FeedUnread::NotKnown);
        }
        let origin = self.started.declared.authority.origin()?;
        if self.authority_feed().is_removed_from(origin) {
            return None;
        }
        self.started
            .route_closed
            .as_ref()
            .map(|closed| FeedUnread::ClosedRoute(*closed))
    }

    /// The targets the wait owes that are live now.
    fn what_is_owed_now(&self, held: &[Owed], most: usize) -> Option<OwedNow> {
        let (in_memory, full_in_memory) = self
            .feed_runtime()
            .map_or((Vec::new(), false), |feed| feed.what_the_scan_owes());
        // A host that reads its feed asks it again once room is made, so an entry whose target is
        // not live does not count toward the cap. A host that reads none has nothing to make room
        // for, and a list of the cap's length may have kept a target out.
        let reads_a_feed = self
            .feed_runtime()
            .is_some_and(|feed| !feed.is_read_no_more());
        let live = self.target_liveness();
        let mut targets: Vec<Target> = held
            .iter()
            .map(|entry| entry.target)
            .chain(in_memory)
            .collect();
        targets.sort();
        targets.dedup();
        targets.retain(|target| live(target));
        if targets.is_empty() {
            return None;
        }
        let records = self.devices.devices().unwrap_or_default();
        let owners: Vec<(kr_protocol::ids::DeviceId, kr_protocol::ids::GrantId)> = records
            .iter()
            .filter(|record| {
                record.is_paired()
                    && record.revoked_at_ms.is_none()
                    && record
                        .grant
                        .actions
                        .contains(&kr_protocol::rights::ActionRight::HostManage)
            })
            .map(|record| (record.device_id, record.grant.grant_id))
            .collect();
        let every_owner = !owners.is_empty()
            && owners.iter().all(|(device, grant)| {
                targets.contains(&Target::Device(*device))
                    || targets.contains(&Target::Grant(*grant))
            });
        // A pairing grant is revoked by revoking the device that holds it, and `kr share revoke`
        // does not know it: the person is told the device.
        let mut named: Vec<Target> = targets
            .iter()
            .map(|target| match target {
                Target::Grant(grant) => records
                    .iter()
                    .find(|record| {
                        record.grant.grant_id == *grant && record.revoked_at_ms.is_none()
                    })
                    .map_or(*target, |record| Target::Device(record.device_id)),
                Target::Device(_) => *target,
            })
            .collect();
        named.sort();
        named.dedup();
        let held_count = if reads_a_feed {
            held.iter().filter(|entry| live(&entry.target)).count()
        } else {
            held.len()
        };
        Some(OwedNow {
            named,
            full: full_in_memory || held_count >= most,
            every_owner,
            catching_up: self.may_be_catching_up(),
            making_room: self.is_making_room(),
            feed_unread: self.feed_unread(),
        })
    }

    /// Whether this host may be behind its feed: it knows it is, or it reads a feed that no scan of
    /// this run has read through. A host that reads no feed, or whose feed removed it, is not.
    fn may_be_catching_up(&self) -> bool {
        self.policy().behind_its_feed()
            || self.feed_runtime().is_some_and(|feed| {
                !feed.has_read_the_feed_through() && !feed.has_scanned_the_feed_to_its_end()
            })
            || self.feed_unread().is_some()
    }

    /// Whether a scan of this run has read a feed that has not removed this host to its end, the
    /// host has caught up with it, and the cap kept an entry out of the list.
    fn is_making_room(&self) -> bool {
        !self.policy().behind_its_feed()
            && self.feed_runtime().is_some_and(|feed| {
                feed.has_scanned_the_feed_to_its_end() && !feed.has_read_the_feed_through()
            })
    }

    /// A feed that removed this host is read no more, so a pass that found the registry behind it
    /// and stopped before the catch-up leaves that refusal up for good. The wait for the policy
    /// found restored refuses the same grants and is ended by the person at this machine, so it
    /// takes the refusal's place. Says whether it ended the refusal.
    ///
    /// The refusal for being behind can stand without the wait: the finding raises it and then
    /// writes the record, and a write that failed leaves the refusal alone. The removal then
    /// raises the wait first, in memory, and tries the record again (a failure is said and left to
    /// the next start), before it lowers the refusal. The host read nothing from the feed in that
    /// state, so what the confirmation ends serves every device the feed revoked since the copy.
    pub(crate) async fn end_a_catch_up_that_a_removed_feed_leaves(&self) -> bool {
        let mut kept = self.restored_policy.lock().await;
        if !self.policy().behind_its_feed() {
            return false;
        }
        if !self.policy().restored_policy_waits() {
            self.move_a_feed_refusal(
                RemoteRefusal::RESTORED_POLICY_WAITS,
                true,
                crate::grants::HostPolicy::restored_policy_waits,
                crate::grants::HostPolicy::set_restored_policy_waits,
            )
            .await;
            if let Err(error) = kept.ensure(
                restored::subject_of(&self.policy().snapshot()),
                self.wall_now_ms(),
            ) {
                eprintln!(
                    "kr-controller: could not write the record of the policy this host found restored: \
                     {error}"
                );
            }
        }
        self.move_a_feed_refusal(
            RemoteRefusal::BEHIND_ITS_FEED,
            false,
            crate::grants::HostPolicy::behind_its_feed,
            crate::grants::HostPolicy::set_behind_its_feed,
        )
        .await;
        true
    }

    /// What the doctor says of a restored policy that waits for the person at this machine, none
    /// when nothing waits. It reads the record when it is asked, and not through the lock the
    /// changes take, so a host that no longer reads a feed says it all the same.
    pub(super) fn restored_policy_check(&self) -> Option<DoctorCheck> {
        use kr_protocol::hostinfo::export::Sentence;

        let policy = self.policy();
        if !policy.restored_policy_waits() {
            return None;
        }
        let record = restored::read(&restored::file_beside(&self.paths().registry_database()));
        let snapshot = policy.snapshot();
        let mut detail = Sentence::new().stated(
            "this host found the policy it holds restored from an earlier state, and refuses \
             every grant but the owner's at this machine until the person at this machine has \
             confirmed it; it holds ",
        );
        detail = detail
            .number(snapshot.enrolments.len() as u64)
            .stated(" organisation enrolments, exclusive organisation management is ")
            .stated(if snapshot.exclusively_managed {
                "on"
            } else {
                "off"
            });
        detail = match snapshot.offline.0 {
            Some(offline) => detail
                .stated(", and personal remote access is bounded to ")
                .number(offline.maximum_offline_ms.get())
                .stated(" milliseconds without a synchronisation"),
            None => detail.stated(", and personal remote access is not bounded"),
        };
        let unreadable = matches!(record, Found::Unreadable(_));
        if unreadable {
            detail = detail.stated(
                "; the record of the restore cannot be read, and the list in it of what the wait \
                 owes is lost",
            );
        }
        let held: &[Owed] = match &record {
            Found::Record(record) => &record.owed,
            _ => &[],
        };
        let owing = self.what_the_confirmation_waits_for(held, restored::MOST_OWED);
        let unread = self.feed_unread();
        let every_owner = matches!(&owing, Some(Owing::Targets(owed)) if owed.every_owner);
        let making_room = matches!(&owing, Some(Owing::Targets(owed)) if owed.making_room);
        // The steps that remove the record come only once the host has caught up with its feed: a
        // record removed before that is written again at the next start.
        let behind = policy.behind_its_feed();
        let not_compared = !behind && self.may_be_catching_up();
        if behind {
            detail = detail.stated(
                "; this host is still catching up with its authority feed, so the policy it \
                 holds is not yet the one it will hold, and a confirmation is refused until it \
                 has: the catch-up stops while a page of the feed cannot be reached, the feed \
                 refuses a request, or a write fails, which the feed check says, and the steps \
                 that end this wait are given once it has caught up",
            );
        }
        detail = match owing {
            None => detail,
            Some(Owing::AScanThrough) => detail.stated(
                "; a confirmation is refused until a scan of this run has read this host's \
                 authority feed through and written what it owes, and none has yet",
            ),
            Some(Owing::FeedNotRead(cause)) => cause.the_check_says(detail),
            Some(Owing::Targets(owed)) => {
                let detail = owed.named.iter().take(MOST_NAMED).fold(
                    detail.stated(
                        "; a confirmation is refused while a device or share that requests the \
                         authority feed holds or held name is live here, and this host owes it",
                    ),
                    |detail, target| match target {
                        Target::Device(device) => detail.stated("; device ").identifier(device),
                        Target::Grant(grant) => detail
                            .stated("; share ")
                            .identifier(&kr_protocol::ids::DeviceId::new(grant.get())),
                    },
                );
                let detail = match owed.named.len().saturating_sub(MOST_NAMED) {
                    0 => detail,
                    beyond => detail
                        .stated("; ")
                        .number(beyond as u64)
                        .stated(" more are not listed"),
                };
                let detail = if owed.full {
                    detail.stated("; the list this host keeps is full, so more may be owed")
                } else {
                    detail
                };
                let detail = match &owed.feed_unread {
                    Some(cause) => cause.the_check_says(detail),
                    None => detail,
                };
                if owed.every_owner && (behind || not_compared) {
                    detail.stated(match &owed.feed_unread {
                        Some(cause) => cause.the_steps_that_keep_one_are_given(),
                        None => {
                            "; these are every owner device of this host, so do not revoke all \
                             of them: the steps that keep one are given once a scan of this run \
                             has read the authority feed through and the host has caught up \
                             with it"
                        }
                    })
                } else if owed.every_owner && owed.making_room {
                    detail.stated(
                        "; these are every owner device of this host and the list is full, so do \
                         not revoke all of them: the remedy says how to revoke the others while \
                         keeping one",
                    )
                } else if owed.every_owner {
                    detail.stated(
                        "; these are every owner device of this host, so revoking all of them \
                         would leave no way to pair another: the remedy gives the steps that keep \
                         one, which remove the file `restored-policy.cbor` beside the registry \
                         database, and the refusal of `kr host policy --confirm` gives its full \
                         path",
                    )
                } else {
                    detail
                }
            }
        };
        Some(DoctorCheck::new(
            "restored-policy",
            "The policy this host holds was not found restored",
            DoctorStatus::Warning,
            detail,
            // The steps that keep an owner device come first: the detail says the remedy gives them
            // whenever the list names every owner device, a record that cannot be read included.
            Some(if let Some(cause) = &unread {
                cause.the_remedy()
            } else if behind || (not_compared && every_owner) {
                BEHIND_REMEDY
            } else if every_owner && making_room {
                FULL_OWNER_REMEDY
            } else if every_owner {
                OWNER_ROUTE_REMEDY
            } else if unreadable {
                UNREADABLE_REMEDY
            } else {
                WAITS_REMEDY
            }),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grants::StoredPolicy;
    use crate::grants::restored::Record;
    use kr_protocol::ids::AuthorityRevision;
    use kr_protocol::scalars::{Digest256, Nullable, TimestampMs};

    fn row() -> StoredPolicy {
        StoredPolicy {
            accepted_floor: AuthorityRevision::new(3),
            utc_floor_ms: TimestampMs::new(10),
            exclusively_managed: false,
            offline: Nullable::null(),
            enrolments: Vec::new(),
            lease_records: Vec::new(),
        }
    }

    fn a_kept() -> (tempfile::TempDir, Kept) {
        let directory = tempfile::tempdir().expect("a directory");
        let file = restored::file_beside(&directory.path().join("registry.sqlite"));
        (directory, Kept::new(file))
    }

    /// A client at this machine, registered at the revision in force, and the admission of a call
    /// it makes that runs out at `deadline`, or a minute from now when none is given.
    fn admitted(
        controller: &Controller,
        deadline: Option<kr_transport::clock::ContinuousInstant>,
    ) -> (kr_protocol::ids::ConnectionId, AdmittedMutation) {
        let revision = controller.policy().authority_revision();
        let connection_id = kr_protocol::ids::ConnectionId::new(kr_ipc::new_uuid());
        let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
        controller.admitted_write().insert(
            connection_id,
            crate::service::AdmittedConnection::local(
                actor,
                revision,
                kr_protocol::local::LocalClientKind::Cli,
            ),
        );
        let carried = AdmittedMutation {
            connection_id,
            admitted_revision: revision,
            deadline: deadline.or_else(|| {
                controller
                    .clock
                    .now()
                    .checked_add(std::time::Duration::from_secs(60))
            }),
        };
        (connection_id, carried)
    }

    /// A mirror that cannot be read is a wait, and the record naming the row comes first. A record
    /// that cannot be written stops the start, so the mirror is not replaced and the only evidence
    /// of what it held is not lost.
    #[test]
    fn an_unreadable_mirror_is_a_wait_once_the_record_is_written_and_a_start_that_cannot_write_it_stops()
     {
        let (_directory, mut kept) = a_kept();
        let waits =
            Controller::wait_for_a_restored_policy(&mut kept, Some(&row()), true, 77).expect("ok");
        assert!(waits, "the host waits");
        assert_eq!(
            restored::read(kept.file()),
            Found::Record(Record::of(
                restored::subject_of(&row()),
                TimestampMs::new(77)
            )),
            "and the record naming the row is on disk"
        );

        let (_directory, mut obstructed) = a_kept();
        std::fs::create_dir(obstructed.file()).expect("an obstacle");
        let stopped =
            Controller::wait_for_a_restored_policy(&mut obstructed, Some(&row()), true, 77);
        assert!(
            stopped.is_err(),
            "a start that cannot write the record stops: {stopped:?}"
        );
    }

    /// Each thing a start can find at the file's place, with a mirror that reads.
    #[test]
    fn a_start_waits_for_a_record_it_finds_and_for_nothing_else() {
        let (_directory, mut kept) = a_kept();
        assert!(
            !Controller::wait_for_a_restored_policy(&mut kept, Some(&row()), false, 5).expect("ok"),
            "no record: today's behaviour"
        );
        restored::write(
            kept.file(),
            &Record::of(Digest256::from_bytes([4; 32]), TimestampMs::new(2)),
        )
        .expect("a record");
        assert!(
            Controller::wait_for_a_restored_policy(&mut kept, Some(&row()), false, 5).expect("ok"),
            "a record naming another row"
        );
        assert_eq!(
            restored::read(kept.file()),
            Found::Record(Record::of(
                restored::subject_of(&row()),
                TimestampMs::new(2)
            )),
            "is rewritten to name the row held, and keeps the moment it was found"
        );
        std::fs::write(kept.file(), b"junk").expect("junk");
        assert!(
            Controller::wait_for_a_restored_policy(&mut kept, Some(&row()), false, 5).expect("ok"),
            "a record that cannot be read"
        );
        assert!(kept.file().is_file(), "is left where it is");
        assert!(
            !Controller::wait_for_a_restored_policy(&mut kept, None, false, 5).expect("ok"),
            "a record that describes no policy waits for nothing"
        );
        assert_eq!(
            restored::read(kept.file()),
            Found::Missing,
            "and is removed"
        );
    }

    /// A finding and a confirmation take the one lock, so a confirmation that passed its check
    /// cannot remove the record a finding has just relied on, and the other way round.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_finding_and_a_confirmation_wait_for_each_other() {
        use crate::service::a_floor_owed_its_record::daemon;

        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        controller
            .find_the_policy_restored()
            .await
            .expect("the finding is written down");
        assert!(controller.restored_policy_waits());

        let held = controller.restored_policy.lock().await;
        let (_, carried) = admitted(&controller, None);
        let mut confirmation = std::pin::pin!(controller.confirm_the_restored_policy(carried));
        let mut finding = std::pin::pin!(controller.find_the_policy_restored());
        let pending = |name: &'static str, polled: std::task::Poll<()>| {
            assert!(polled.is_pending(), "{name} waits for the lock");
        };
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        pending(
            "the confirmation",
            std::future::Future::poll(confirmation.as_mut(), &mut cx).map(|_| ()),
        );
        pending(
            "the finding",
            std::future::Future::poll(finding.as_mut(), &mut cx).map(|_| ()),
        );
        drop(held);

        // Whichever takes the lock first, they leave the wait and the record in step.
        let (confirmed, found) = tokio::join!(confirmation, finding);
        confirmed.expect("the confirmation is answered");
        found.expect("the finding is written down");
        let record = restored::read(&restored::file_beside(
            &controller.paths().registry_database(),
        ));
        assert_eq!(
            controller.restored_policy_waits(),
            matches!(record, Found::Record(_)),
            "a wait stands exactly when its record does"
        );
    }
    fn a_device(byte: u8) -> Target {
        Target::Device(kr_protocol::ids::DeviceId::new(
            kr_protocol::scalars::Uuid::from_bytes([byte; 16]),
        ))
    }

    /// A list write, like a finding, takes the record's lock, and writes only while a wait stands:
    /// a scan that ends after the confirmation cannot write a record that would make the next
    /// start wait again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_list_write_after_a_lift_writes_nothing() {
        use crate::service::a_floor_owed_its_record::daemon;

        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        let file = restored::file_beside(&controller.paths().registry_database());
        assert_eq!(
            controller
                .keep_the_list("feed", &[a_device(1)], &[], || |_: &Target| true)
                .await
                .expect("answered"),
            OwedWrite::NotWaiting,
            "no wait stands, so there is nothing to write into"
        );
        assert_eq!(restored::read(&file), Found::Missing);

        controller
            .find_the_policy_restored()
            .await
            .expect("the finding is written down");
        assert_eq!(
            controller
                .keep_the_list("feed", &[a_device(1)], &[], || |_: &Target| true)
                .await
                .expect("answered"),
            OwedWrite::Kept {
                full: false,
                added: vec![a_device(1)]
            }
        );
        let Found::Record(held) = restored::read(&file) else {
            panic!("the record is there");
        };
        assert_eq!(held.owed.len(), 1);

        let (_, carried) = admitted(&controller, None);
        let confirmed: HostPolicyConfirmResult = controller
            .confirm_the_restored_policy(carried)
            .await
            .expect("answered")
            .to_typed()
            .expect("an answer");
        assert!(confirmed.lifted);
        assert_eq!(
            controller
                .keep_the_list("feed", &[a_device(2)], &[], || |_: &Target| true)
                .await
                .expect("answered"),
            OwedWrite::NotWaiting,
            "a scan that ends after the confirmation writes nothing"
        );
        assert_eq!(restored::read(&file), Found::Missing);
    }

    /// A list write and a confirmation take the one lock, so a confirmation that passed its check
    /// does not remove a record a write has just changed, and the other way round.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_list_write_and_a_confirmation_wait_for_each_other() {
        use crate::service::a_floor_owed_its_record::daemon;

        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        controller
            .find_the_policy_restored()
            .await
            .expect("the finding is written down");
        let held = controller.restored_policy.lock().await;
        let (_, carried) = admitted(&controller, None);
        let mut confirmation = std::pin::pin!(controller.confirm_the_restored_policy(carried));
        let named = [a_device(1)];
        let mut writing =
            std::pin::pin!(controller.keep_the_list("feed", &named, &[], || |_: &Target| true));
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        assert!(
            std::future::Future::poll(confirmation.as_mut(), &mut cx).is_pending(),
            "the confirmation waits for the lock"
        );
        assert!(
            std::future::Future::poll(writing.as_mut(), &mut cx).is_pending(),
            "the write waits for the lock"
        );
        drop(held);
        let (confirmed, written) = tokio::join!(confirmation, writing);
        confirmed.expect("the confirmation is answered");
        let written = written.expect("the write is answered");
        let record = restored::read(&restored::file_beside(
            &controller.paths().registry_database(),
        ));
        assert_eq!(
            controller.restored_policy_waits(),
            matches!(record, Found::Record(_)),
            "a wait stands exactly when its record does"
        );
        match (written, record) {
            (OwedWrite::NotWaiting, Found::Missing) => {}
            (OwedWrite::Kept { .. }, Found::Missing) => {}
            (_, other) => panic!("the write and the confirmation left {other:?}"),
        }
    }

    /// A registry that cannot be read shows every target live, so a list is never shortened by a
    /// fault; a target it does not hold is not live.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_registry_that_cannot_be_read_shows_every_target_live() {
        use crate::service::a_floor_owed_its_record::daemon;

        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        assert!(
            !controller.target_liveness()(&a_device(1)),
            "the registry holds no such device"
        );
        rusqlite::Connection::open(controller.paths().registry_database())
            .expect("the registry opens")
            .execute_batch("DROP TABLE network_devices;")
            .expect("the table is gone");
        assert!(
            controller.target_liveness()(&a_device(1)),
            "a read that fails counts the target as live"
        );
    }

    /// The confirmation is refused while the host is still catching up with its feed, since the
    /// policy it holds is not yet the one it will hold, and lifts the wait once it has.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_confirmation_is_refused_while_the_host_is_behind_its_feed() {
        use crate::grants::HostPolicy;
        use crate::service::a_floor_owed_its_record::daemon;

        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        let (_, carried) = admitted(&controller, None);
        controller
            .move_a_feed_refusal(
                RemoteRefusal::BEHIND_ITS_FEED,
                true,
                HostPolicy::behind_its_feed,
                HostPolicy::set_behind_its_feed,
            )
            .await;
        let refused = controller.confirm_the_restored_policy(carried).await;
        assert!(
            matches!(&refused, Err(ControllerError::PermissionDenied { detail }) if detail.contains("catching up")),
            "a host that knows it is behind its feed but has not yet written the record is still \
             catching up, and nothing waited yet to be lifted: {refused:?}"
        );
        controller
            .move_a_feed_refusal(
                RemoteRefusal::BEHIND_ITS_FEED,
                false,
                HostPolicy::behind_its_feed,
                HostPolicy::set_behind_its_feed,
            )
            .await;

        controller
            .find_the_policy_restored()
            .await
            .expect("the finding is written down");
        controller
            .move_a_feed_refusal(
                RemoteRefusal::BEHIND_ITS_FEED,
                true,
                HostPolicy::behind_its_feed,
                HostPolicy::set_behind_its_feed,
            )
            .await;
        let refused = controller.confirm_the_restored_policy(carried).await;
        assert!(
            matches!(&refused, Err(ControllerError::PermissionDenied { detail }) if detail.contains("catching up")),
            "{refused:?}"
        );
        assert!(
            controller.restored_policy_waits(),
            "and the wait stands, with its record"
        );
        assert!(matches!(
            restored::read(&restored::file_beside(
                &controller.paths().registry_database()
            )),
            Found::Record(_)
        ));

        controller
            .move_a_feed_refusal(
                RemoteRefusal::BEHIND_ITS_FEED,
                false,
                HostPolicy::behind_its_feed,
                HostPolicy::set_behind_its_feed,
            )
            .await;
        let confirmed: HostPolicyConfirmResult = controller
            .confirm_the_restored_policy(carried)
            .await
            .expect("the host has caught up")
            .to_typed()
            .expect("an answer");
        assert!(confirmed.lifted);
        assert!(!controller.restored_policy_waits());
    }

    /// A confirmation can wait for the record's lock behind a finding, which waits for the writes
    /// to the pairing records that were under way. The registration or the deadline it was
    /// accepted under can lapse meanwhile, and then it removes nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_confirmation_whose_admission_lapses_while_it_waits_for_the_record_removes_nothing() {
        use crate::service::a_floor_owed_its_record::daemon;

        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        controller
            .find_the_policy_restored()
            .await
            .expect("the finding is written down");
        let record = || {
            restored::read(&restored::file_beside(
                &controller.paths().registry_database(),
            ))
        };
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);

        // The registration is withdrawn while the call waits for the lock.
        let (connection, carried) = admitted(&controller, None);
        let held = controller.restored_policy.lock().await;
        let mut confirmation = std::pin::pin!(controller.confirm_the_restored_policy(carried));
        assert!(
            std::future::Future::poll(confirmation.as_mut(), &mut cx).is_pending(),
            "the call waits for the lock"
        );
        controller.admitted_withdraw().remove(&connection);
        drop(held);
        let refused = confirmation.await;
        assert!(
            matches!(&refused, Err(ControllerError::PermissionDenied { .. })),
            "a registration withdrawn while the call waited: {refused:?}"
        );
        assert!(controller.restored_policy_waits(), "the wait stands");
        assert!(matches!(record(), Found::Record(_)), "with its record");

        // The deadline passes while the call waits for the lock.
        let (_, carried) = admitted(&controller, Some(controller.clock.now()));
        let held = controller.restored_policy.lock().await;
        let mut confirmation = std::pin::pin!(controller.confirm_the_restored_policy(carried));
        assert!(std::future::Future::poll(confirmation.as_mut(), &mut cx).is_pending());
        drop(held);
        let refused = confirmation.await;
        assert!(
            matches!(&refused, Err(ControllerError::WindowExpired { .. })),
            "a deadline that passed while the call waited: {refused:?}"
        );
        assert!(controller.restored_policy_waits(), "the wait stands");
        assert!(matches!(record(), Found::Record(_)), "with its record");

        // The control: an admission that stands lifts it.
        let (_, carried) = admitted(&controller, None);
        let confirmed: HostPolicyConfirmResult = controller
            .confirm_the_restored_policy(carried)
            .await
            .expect("an admission that stands")
            .to_typed()
            .expect("an answer");
        assert!(confirmed.lifted);
        assert_eq!(record(), Found::Missing);
    }
}
