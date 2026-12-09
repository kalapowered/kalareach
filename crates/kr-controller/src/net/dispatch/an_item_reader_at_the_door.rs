//! Who is shown a quiet item at a device's door: only a paired owner device whose connection
//! selected the item capability. Every other reader is excluded by the same one rule, which the
//! attention path and the forwarded questions both ask.

use kr_protocol::envelope::{ControlFrame, Outcome, Response};
use kr_protocol::grant::GrantExpiry;
use kr_protocol::ids::AuthorityRevision;
use kr_protocol::method::Method;
use kr_protocol::question::QuestionReadParams;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::Nullable;

use super::a_share_that_names_a_current_decision::{
    Holding, device_read, holding_grant, holds_question_reads, world,
};
use super::acting::{Acting, Held};
use super::{sees_file_items, sees_items};

/// A grant to one device that carries the viewing right and, when `owner`, the right that makes a
/// paired device an owner device.
fn acting(owner: bool, held: Held) -> Acting {
    let (mut grant, _) =
        crate::service::net::tests::granted(GrantExpiry::Never, AuthorityRevision::new(1));
    if owner {
        grant.actions = [ActionRight::SessionView, ActionRight::HostManage]
            .into_iter()
            .collect();
    }
    Acting { grant, held }
}

#[test]
fn only_an_owner_device_that_selected_the_capability_is_shown_items() {
    // The one reader: the device's own pairing grant, with the owner's right, on a connection that
    // selected the capability.
    assert!(sees_items(true, &acting(true, Held::Pairing)));
    // The same device on a connection that did not select it: it learns nothing of items.
    assert!(!sees_items(false, &acting(true, Held::Pairing)));
    // A paired device that is no owner device.
    assert!(!sees_items(true, &acting(false, Held::Pairing)));
    // A guest of a shared session: a share, even one that carries the owner's right.
    assert!(!sees_items(true, &acting(true, Held::Share)));
    assert!(!sees_items(true, &acting(false, Held::Share)));
    assert!(!sees_items(false, &acting(false, Held::Share)));
}

/// What a worker that reads the item member states: the scope of a forwarded read, and the reach
/// of an item.
fn states_items() -> kr_protocol::scalars::CanonicalSet<kr_protocol::ids::CapabilityId> {
    let mut stated = holds_question_reads();
    stated.insert(
        kr_protocol::ids::CapabilityId::new(kr_protocol::local::FORWARDED_ITEM_REACH)
            .expect("a capability identifier"),
    );
    stated
}

/// A device paired with the owner's right when `owner`, and with the right to view alone when not.
fn device(
    controller: &crate::service::Controller,
    byte: u8,
    owner: bool,
) -> crate::service::net::devices::DeviceRecord {
    let (mut grant, _) = crate::service::net::tests::granted(
        GrantExpiry::Never,
        controller.policy().authority_revision(),
    );
    if owner {
        grant.actions = [ActionRight::SessionView, ActionRight::HostManage]
            .into_iter()
            .collect();
    }
    holding_grant(controller, byte, grant)
}

/// What a worker is told about items when a device reads the session's questions through the door:
/// the member of the forwarded frame, which is what the worker's own gate reads.
async fn told_to_the_worker(
    stated: kr_protocol::scalars::CanonicalSet<kr_protocol::ids::CapabilityId>,
    readers: &[(u8, bool, bool)],
) -> Vec<bool> {
    let (world, holding) = world(Holding::default(), stated).await;
    let mut told = Vec::new();
    for (byte, owner, selected) in readers {
        let device = device(&world.controller, *byte, *owner);
        let mut connection = super::RemoteConnection::for_test(&world.controller, device);
        connection.items_selected = *selected;
        let read = device_read(
            u64::from(*byte),
            Method::QuestionRead,
            &QuestionReadParams {
                session_id: world.session_id,
                question_id: Nullable::null(),
                include_resolved: true,
            },
        );
        let answered = connection.read(&read).await;
        assert!(
            matches!(
                answered,
                ControlFrame::Response(Response {
                    outcome: Outcome::Ok(_),
                    ..
                })
            ),
            "the read of reader {byte:#x} is answered: {answered:?}"
        );
        let held = holding.lock().expect("held");
        told.push(
            held.forwarded
                .last()
                .expect("the read reached the worker")
                .items_readable,
        );
    }
    told
}

/// The door tells a worker that a read may be shown items only for an owner device on a connection
/// that selected the capability, and only a worker that states the reach is told anything: the
/// frame to an older worker is the frame it always was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_worker_is_told_a_read_may_see_items_only_for_an_owner_device_that_selected_them() {
    // (device byte, owner device, connection selected the capability)
    let readers = [
        (0x21, true, true),
        (0x22, true, false),
        (0x23, false, true),
        (0x24, false, false),
    ];
    assert_eq!(
        told_to_the_worker(states_items(), &readers).await,
        vec![true, false, false, false],
        "a worker that states the reach"
    );
    assert_eq!(
        told_to_the_worker(holds_question_reads(), &readers).await,
        vec![false, false, false, false],
        "a worker that does not state it is told nothing"
    );
}

#[test]
fn only_an_owner_device_that_selected_the_file_capability_is_shown_file_items() {
    // The one reader: the device's own pairing grant, with the owner's right, on a connection that
    // selected the file capability.
    assert!(sees_file_items(true, &acting(true, Held::Pairing)));
    // The same device on a connection that did not select it: it learns nothing of files, whatever
    // else it selected.
    assert!(!sees_file_items(false, &acting(true, Held::Pairing)));
    // A paired device that is no owner device.
    assert!(!sees_file_items(true, &acting(false, Held::Pairing)));
    // A guest of a shared session: a share, even one that carries the owner's right.
    assert!(!sees_file_items(true, &acting(true, Held::Share)));
    assert!(!sees_file_items(true, &acting(false, Held::Share)));
    assert!(!sees_file_items(false, &acting(false, Held::Share)));
}

/// What a worker states, for a reader: the scope of a forwarded read, with the reach of a link
/// item, the reach of a file item, both or neither.
fn states(
    links: bool,
    files: bool,
) -> kr_protocol::scalars::CanonicalSet<kr_protocol::ids::CapabilityId> {
    let mut stated = holds_question_reads();
    for (stating, name) in [
        (links, kr_protocol::local::FORWARDED_ITEM_REACH),
        (files, kr_protocol::local::FORWARDED_OFFER),
    ] {
        if stating {
            stated.insert(
                kr_protocol::ids::CapabilityId::new(name).expect("a capability identifier"),
            );
        }
    }
    stated
}

/// What a worker is told of the two forms when a device reads the session's questions through the
/// door: the pair of members of the forwarded frame.
async fn told_both_forms_to_the_worker(
    stated: kr_protocol::scalars::CanonicalSet<kr_protocol::ids::CapabilityId>,
    readers: &[(u8, bool, bool, bool)],
) -> Vec<(bool, bool)> {
    let (world, holding) = world(Holding::default(), stated).await;
    let mut told = Vec::new();
    for (byte, owner, selected_links, selected_files) in readers {
        let device = device(&world.controller, *byte, *owner);
        let mut connection = super::RemoteConnection::for_test(&world.controller, device);
        connection.items_selected = *selected_links;
        connection.files_selected = *selected_files;
        let read = device_read(
            u64::from(*byte),
            Method::QuestionRead,
            &QuestionReadParams {
                session_id: world.session_id,
                question_id: Nullable::null(),
                include_resolved: true,
            },
        );
        let answered = connection.read(&read).await;
        assert!(
            matches!(
                answered,
                ControlFrame::Response(Response {
                    outcome: Outcome::Ok(_),
                    ..
                })
            ),
            "the read of reader {byte:#x} is answered: {answered:?}"
        );
        let held = holding.lock().expect("held");
        let last = held.forwarded.last().expect("the read reached the worker");
        told.push((last.items_readable, last.file_items_readable));
    }
    told
}

/// The older-and-newer pairs of the two item capabilities, decided at the door: each worker (one
/// that states neither member's capability, the link's alone, the file's alone, both) against each
/// owner device (the link capability alone, the file capability alone, both, neither), and a
/// device that is no owner device. A worker is told a member only when it states the capability
/// that reads it, and a device that selected the link capability alone is never told of a file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_worker_is_told_only_the_members_it_reads_for_each_pair_of_item_capabilities() {
    // (device byte, owner device, selected the link capability, selected the file capability)
    let readers = [
        (0x31, true, true, false),
        (0x32, true, false, true),
        (0x33, true, true, true),
        (0x34, true, false, false),
        (0x35, false, true, true),
    ];
    for (links, files, expected) in [
        // A worker built before items: told nothing.
        (false, false, [(false, false); 5]),
        // A worker of the link carrier: the link member alone.
        (
            true,
            false,
            [
                (true, false),
                (false, false),
                (true, false),
                (false, false),
                (false, false),
            ],
        ),
        // A worker that serves offers alone: the file member alone.
        (
            false,
            true,
            [
                (false, false),
                (false, true),
                (false, true),
                (false, false),
                (false, false),
            ],
        ),
        // A worker of this release: each member for the capability the device selected.
        (
            true,
            true,
            [
                (true, false),
                (false, true),
                (true, true),
                (false, false),
                (false, false),
            ],
        ),
    ] {
        assert_eq!(
            told_both_forms_to_the_worker(states(links, files), &readers).await,
            expected.to_vec(),
            "a worker that states the link reach {links} and the offer capability {files}"
        );
    }
}
