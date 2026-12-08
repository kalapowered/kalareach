//! Who is shown a quiet item at a device's door: only a paired owner device whose connection
//! selected the item capability. Every other reader is excluded by the same one rule, which the
//! attention path and the forwarded questions both ask.

use kr_protocol::grant::GrantExpiry;
use kr_protocol::ids::AuthorityRevision;
use kr_protocol::rights::ActionRight;

use super::acting::{Acting, Held};
use super::sees_items;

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
