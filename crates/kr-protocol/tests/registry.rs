//! Invariants of the method and authority table.

use std::collections::BTreeSet;

use kr_protocol::actor::ActorIngress;
use kr_protocol::authority::{
    AuthorityDecision, CapabilityRequirement, ConfirmationRequirement, DenialReason, EffectClass,
    FreshnessRequirement, HistoryFilter, IdempotencyBehaviour, RequiredAuthority, RequiredRight,
    RightCondition,
};
use kr_protocol::error::ErrorCode;
use kr_protocol::method::{
    Method, MethodGroup, MethodName, MethodVersion, REGISTRY, decide, lookup,
};
use kr_protocol::rights::ActionRight;

/// KR-REQ-23.53: every method has exactly one authority entry.
#[test]
fn every_method_has_exactly_one_entry_in_declaration_order() {
    assert_eq!(REGISTRY.len(), Method::ALL.len());
    for (index, method) in Method::ALL.iter().enumerate() {
        let entry = &REGISTRY[index];
        assert_eq!(entry.method, *method, "registry order at index {index}");
        assert_eq!(entry.name, method.as_str());
        assert_eq!(entry.group, method.group());
        assert_eq!(method.entry().name, method.as_str());
    }
}

#[test]
fn method_names_are_unique_and_well_formed() {
    let mut seen = BTreeSet::new();
    for method in Method::ALL {
        let name = method.as_str();
        assert!(seen.insert(name), "duplicate method name {name}");
        let parsed = MethodName::new(name).unwrap_or_else(|_| panic!("{name} is not well formed"));
        assert_eq!(parsed.method(), Some(*method));
        assert_eq!(Method::from_wire(name), Some(*method));
    }
}

#[test]
fn every_group_in_the_specification_table_has_methods() {
    let groups: BTreeSet<MethodGroup> = Method::ALL.iter().map(|method| method.group()).collect();
    for group in [
        MethodGroup::HostAndEnvironment,
        MethodGroup::Pairing,
        MethodGroup::Devices,
        MethodGroup::PluginCatalogues,
        MethodGroup::Plugins,
        MethodGroup::PluginActions,
        MethodGroup::QuestionSource,
        MethodGroup::QuestionUserInterface,
        MethodGroup::SkillSetup,
        MethodGroup::Sessions,
        MethodGroup::Attachments,
        MethodGroup::Input,
        MethodGroup::RootIntegration,
        MethodGroup::ShellLaunch,
        MethodGroup::AgentState,
        MethodGroup::AgentMutations,
        MethodGroup::DraftsAndMedia,
        MethodGroup::ProjectRepositories,
        MethodGroup::Workspaces,
        MethodGroup::ChangesAndDiffs,
        MethodGroup::ReviewAndAttention,
        MethodGroup::PendingActionControl,
        MethodGroup::OwnerConfirmation,
        MethodGroup::StateRecovery,
        MethodGroup::Sharing,
        MethodGroup::Services,
        MethodGroup::Voice,
        MethodGroup::Automation,
    ] {
        assert!(groups.contains(&group), "no methods in {group:?}");
    }
    assert_eq!(groups.len(), 28, "the specification lists 28 method groups");
}

/// KR-REQ-23.26: the six pairing methods are listed with the rest of the section 23 table.
#[test]
fn the_required_methods_of_the_specification_table_are_all_listed() {
    // Every method named in the section 23 method-groups table, plus the transfer methods named in
    // section 14 under "upload/download methods".
    let required = [
        "host.info",
        "environment.list",
        "environment.capabilities",
        "host.doctor",
        "pair.invite",
        "pair.redeem",
        "pair.finish",
        "pair.confirm",
        "pair.cancel",
        "pair.status",
        "device.list",
        "device.revoke",
        "device.preview_key.update",
        "device.push.register",
        "device.keys.complete",
        "catalogue.list",
        "catalogue.add",
        "catalogue.sync",
        "catalogue.pin",
        "catalogue.remove",
        "plugin.list",
        "plugin.install",
        "plugin.remove",
        "plugin.pin",
        "plugin.enable",
        "plugin.disable",
        "plugin.grant",
        "plugin.capabilities",
        "plugin.action.invoke",
        "question.create",
        "question.read_own",
        "question.cancel_own",
        "alert.create",
        "agent.signal.set",
        "item.create",
        "question.read",
        "question.answer",
        "question.cancel",
        "agent_tools.install",
        "agent_tools.install_user",
        "agent_tools.status",
        "agent_tools.remove",
        "session.list",
        "session.create",
        "session.read",
        "session.close",
        "session.describe",
        "session.rename",
        "session.attach",
        "session.detach",
        "attachment.configure",
        "attachment.viewport",
        "terminal.resize",
        "terminal.geometry.transfer",
        "terminal.palette.set",
        "input.acquire",
        "input.release",
        "input.interrupt",
        "input.write",
        "root.editor.enter",
        "root.editor.leave",
        "root.editor.fence",
        "root.eof.detach",
        "root.command.accepted",
        "shell.launch",
        "agent.capabilities",
        "agent.snapshot",
        "agent.commands",
        "agent.prompt.submit",
        "agent.prompt.queue",
        "agent.turn.steer",
        "agent.turn.cancel",
        "agent.approval.respond",
        "draft.create",
        "draft.update",
        "draft.discard",
        "agent.draft.add_attachment",
        "upload.begin",
        "upload.status",
        "upload.chunk",
        "upload.finish",
        "upload.cancel",
        "download.begin",
        "download.chunk",
        "project.list",
        "project.read",
        "project.init",
        "project.clone",
        "project.adopt",
        "project.operation.cancel",
        "workspace.list",
        "workspace.create",
        "workspace.read",
        "workspace.remove",
        "diff.read",
        "diff.apply",
        "diff.revert",
        "changeset.capture",
        "changeset.read",
        "changeset.materialize",
        "review.read",
        "review.acknowledge",
        "attention.read",
        "attention.acknowledge",
        "visit.acknowledge",
        "action.cancel",
        "owner.confirmation.request",
        "owner.confirmation.complete",
        "events.subscribe",
        "events.snapshot",
        "history.page",
        "history.times",
        "action.read",
        "grant.create",
        "grant.revoke",
        "grant.list",
        "push.installation.register",
        "push.sender.issue",
        "push.sender.renew",
        "push.sender.revoke",
        "mailbox.read",
        "authority.sync",
        "sync.compare_exchange",
        "backup.manifest",
        "voice.start",
        "voice.stop",
        "voice.grant",
        "voice.delegate",
        "voice.context",
        "workflow.install",
        "workflow.enable",
        "workflow.pause",
        "workflow.run",
        "workflow.read",
    ];
    for name in required {
        assert!(
            lookup(name).is_some(),
            "{name} is missing from the registry"
        );
    }

    // Section 23's table is the minimum public surface. These ten entries are the managed-service
    // methods that table does not list, and the groups below add their own. Each is a
    // managed-service method whose credential names the method it was signed for, so a surface
    // section 17 describes and section 23's table does not list still needs an entry here: without
    // one there is no name to sign, and a signature made for one operation would serve for another.
    // Section 23 also requires each effect to carry its own exhaustive entry with its own effect
    // class, so a write never travels under a read entry: the mailbox is written and acknowledged
    // as well as read, and managed storage reads objects and its own status apart from everything
    // it writes. A further managed-service method changes this list and is noticed here.
    let added = [
        ("mailbox.deliver", EffectClass::Write),
        ("mailbox.acknowledge", EffectClass::Write),
        ("storage.status", EffectClass::Read),
        ("storage.retention.set", EffectClass::Write),
        ("storage.upload.create", EffectClass::Write),
        ("storage.upload.part", EffectClass::Write),
        ("storage.upload.complete", EffectClass::Write),
        ("storage.upload.abort", EffectClass::Write),
        ("storage.object.read", EffectClass::Read),
        ("storage.object.delete", EffectClass::Write),
    ];
    for (name, effect) in added {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::Services,
            "{name} is a service method"
        );
        assert_eq!(
            entry.freshness,
            FreshnessRequirement::ServiceCredential,
            "{name} is proven by a service credential"
        );
    }

    // Section 25 gives the review and attention group two operations that section 23's row does
    // not name: a quiet-hours window has to be set before it can defer anything, and the
    // changed-since-last-visit view has to be readable without moving the visit cursor that
    // defines it. Both carry their own exhaustive entry, and neither can mutate code: section 23's
    // rule for this group is that no review method does, and the rights below are the whole of
    // what they require. Quiet hours are the one of the two that is not per actor - one window
    // suppresses the owner's audible delivery - so it asks for host management rather than the
    // scoped view authority that lets an actor read and acknowledge its own inbox.
    let attention = [
        (
            "attention.quiet_hours",
            EffectClass::Write,
            ActionRight::HostManage,
        ),
        ("visit.changed", EffectClass::Read, ActionRight::SessionView),
    ];
    for (name, effect, right) in attention {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::ReviewAndAttention,
            "{name} is a review and attention method"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(right)],
            "{name} asks for one right and nothing that mutates code"
        );
    }

    // Section 1 describes the process bridge and enrolled environments: explicit enrolment of WSL,
    // container, SSH or paired environments, removing an enrolled row, querying the cached
    // inventory without starting anything, and an explicit refresh that can start a stopped
    // environment when asked. Each carries its own exhaustive entry in the host-and-environment group.
    let environments = [
        (
            "environment.enrol",
            EffectClass::Write,
            Some(ActionRight::HostManage),
        ),
        (
            "environment.forget",
            EffectClass::Write,
            Some(ActionRight::HostManage),
        ),
        ("environment.inventory", EffectClass::Read, None),
        (
            "environment.refresh",
            EffectClass::Write,
            Some(ActionRight::HostManage),
        ),
    ];
    for (name, effect, right) in environments {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::HostAndEnvironment,
            "{name} is a host and environment method"
        );
        match right {
            Some(right) => {
                assert_eq!(
                    entry.required_rights,
                    &[RequiredRight::right(right)],
                    "{name} requires host management"
                );
            }
            None => {
                assert!(
                    entry.required_rights.is_empty(),
                    "{name} requires no specific rights beyond local caller"
                );
            }
        }
    }

    // Section 25 documents webhook, Slack, Discord, Telegram and email delivery to a destination
    // the owner configures, and four of them send through a credential the host keeps in its
    // secret store, never in a destination's endpoint. Section 23 names no method that creates a
    // destination, takes one away, lists them or hands the host a credential, so this build adds
    // four. Where content goes and who reads it is the owner's own act at this machine: each is
    // served on the local socket alone, asking for host management, and the one that carries a
    // credential answers nothing that carries it back.
    let delivery = [
        ("delivery.destination.configure", EffectClass::Write),
        ("delivery.destination.remove", EffectClass::Write),
        ("delivery.destination.list", EffectClass::Read),
        ("delivery.destination.secret.set", EffectClass::Write),
        ("network.proxy_login.set", EffectClass::Write),
        ("network.proxy_login.clear", EffectClass::Write),
        // The key for voice calls on the owner's own account is held the same way: on the local
        // socket alone, asking for host management, and answered without the key.
        ("voice.credential.set", EffectClass::Write),
        ("voice.credential.remove", EffectClass::Write),
        ("voice.credential.forget_calls", EffectClass::Write),
    ];
    for (name, effect) in delivery {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::HostAndEnvironment,
            "{name} configures this host"
        );
        assert_eq!(
            entry.ingress,
            &[ActorIngress::LocalIpc],
            "{name} is the owner's alone"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::HostManage)],
            "{name} asks for host management and nothing else"
        );
    }

    // Section 24 turns privacy mode on and off for the whole environment, and section 23 names no
    // method that does. This build adds a write and a read, both in the host-and-environment group:
    // the switch changes what this host retains, so it asks for host management, and so does the
    // read, which lists what the environment kept and what had already left it. The switch is
    // served on the local socket only, since a paired device cannot turn privacy mode on or off;
    // the read is served to a paired device too, whose grant must carry host management. The
    // deletion of a copy that has left the host is a write of its own, served on the local socket
    // only like the switch.
    let privacy: [(&str, EffectClass, &[ActorIngress]); 3] = [
        ("privacy.set", EffectClass::Write, &[ActorIngress::LocalIpc]),
        (
            "privacy.retained.delete",
            EffectClass::Write,
            &[ActorIngress::LocalIpc],
        ),
        (
            "privacy.status",
            EffectClass::Read,
            &[ActorIngress::LocalIpc, ActorIngress::PairedDevice],
        ),
    ];
    for (name, effect, ingress) in privacy {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::HostAndEnvironment,
            "{name} is a host and environment method"
        );
        assert_eq!(entry.ingress, ingress, "{name} is served where it says");
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::HostManage)],
            "{name} asks for host management and nothing else"
        );
    }

    // Managed voice spends an account's balance and managed storage keeps an account's backups, so
    // the host signs an account in on its own, at this machine: a write that starts the sign-in, a
    // write that ends it and a read of where it stands, all served on the local socket alone and
    // asking for host management. A paired device neither starts, ends nor reads them.
    //
    // A host whose storage service is one its owner runs holds a second account there, with a
    // sign-in, a sign-out and a read of its own that are served and asked for in the same way.
    let account: [(&str, EffectClass); 6] = [
        ("account.sign_in", EffectClass::Write),
        ("account.sign_out", EffectClass::Write),
        ("account.status", EffectClass::Read),
        ("account.storage_sign_in", EffectClass::Write),
        ("account.storage_sign_out", EffectClass::Write),
        ("account.storage_status", EffectClass::Read),
    ];
    for (name, effect) in account {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(entry.group, MethodGroup::HostAndEnvironment);
        assert_eq!(
            entry.ingress,
            &[ActorIngress::LocalIpc],
            "{name} is the owner's alone"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::HostManage)],
            "{name} asks for host management and nothing else"
        );
    }

    // A restore reads what the managed storage service holds through the host's own account: one
    // read, served on the local socket alone and asking for host management. A paired device does
    // not read a backup through the host.
    let backup: [(&str, EffectClass); 4] = [
        ("backup.read", EffectClass::Read),
        ("backup.status", EffectClass::Read),
        ("backup.enable", EffectClass::Write),
        ("backup.bundle.write", EffectClass::Write),
    ];
    for (name, effect) in backup {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(entry.group, MethodGroup::HostAndEnvironment);
        assert_eq!(
            entry.ingress,
            &[ActorIngress::LocalIpc],
            "{name} is the owner's alone"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::HostManage)],
            "{name} asks for host management and nothing else"
        );
    }

    // Section 26 ¶4 has a host inventory its live workers before it replaces a control daemon, and
    // defer the replacement when one of them could not be spoken to; the daemon being replaced
    // must first stop starting sessions and let the ones it is starting settle, or a worker could
    // start while it is being inventoried. Section 23 names no method for that, so this build adds
    // the one step the updating release asks of the running daemon: close its gate, settle, say how
    // it was started, and stop. It is served on the host account's own local socket and asks for
    // the right to manage the host, like any change to what the host runs.
    // A stop of the daemon on its local socket is asked the same way and for the same right, which
    // is what restarting it, under an update or by itself, needs.
    let updates = [
        ("host.update.handover", EffectClass::Write),
        ("host.stop", EffectClass::Write),
    ];
    for (name, effect) in updates {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::HostAndEnvironment,
            "{name} changes what this host runs"
        );
        assert_eq!(
            entry.ingress,
            &[ActorIngress::LocalIpc],
            "{name} is the owner's alone"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::HostManage)],
            "{name} asks for host management and nothing else"
        );
    }

    // Section 22 offers descriptions at host setup with their size, a cancel and a disable, and
    // section 23 names no method that does. This build adds one read and two writes in the
    // host-and-environment group, each asking for host management: what is offered and what it
    // costs is read where the owner is (the local socket, or a paired device whose grant carries
    // host management), while the two changes - the settings and the fetch - are made at the host
    // itself and never over a paired device, as privacy mode's switch is.
    let descriptions = [
        ("description.setup", EffectClass::Read),
        ("description.configure", EffectClass::Write),
        ("description.download", EffectClass::Write),
    ];
    for (name, effect) in descriptions {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::HostAndEnvironment,
            "{name} is a host and environment method"
        );
        let ingress: &[ActorIngress] = if effect == EffectClass::Read {
            &[ActorIngress::LocalIpc, ActorIngress::PairedDevice]
        } else {
            &[ActorIngress::LocalIpc]
        };
        assert_eq!(
            entry.ingress, ingress,
            "{name} is served where its effect says"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::HostManage)],
            "{name} asks for host management and nothing else"
        );
    }
    // The disclosed desktop checks take a screen image and start an application, so a read never
    // performs them. One write in the host-and-environment group asks for them, made at the host
    // itself by the owner and never over a paired device.
    let checks = ["environment.capabilities.check"];
    for name in checks {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(
            entry.effect,
            EffectClass::Write,
            "{name} performs the checks"
        );
        assert_eq!(entry.group, MethodGroup::HostAndEnvironment);
        assert_eq!(entry.ingress, &[ActorIngress::LocalIpc]);
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::HostManage)],
            "{name} asks for host management and nothing else"
        );
        assert_eq!(
            decide(name, MethodVersion::V1, ActorIngress::PairedDevice),
            AuthorityDecision::Denied(DenialReason::ForbiddenIngress {
                ingress: ActorIngress::PairedDevice
            }),
            "{name} is not served to a paired device"
        );
    }
    // A paired device is refused the two that change the host, by the registry itself.
    for name in ["description.configure", "description.download"] {
        assert_eq!(
            decide(name, MethodVersion::V1, ActorIngress::PairedDevice),
            AuthorityDecision::Denied(DenialReason::ForbiddenIngress {
                ingress: ActorIngress::PairedDevice
            }),
            "{name} is not served to a paired device"
        );
    }

    // Section 3 has owners explicitly enrol, merge or split machine groups, and section 23 names no
    // method for it. Each environment records its own group and changes it only by its own step,
    // so this build adds the three steps, each on one environment and against the record the
    // owner saw. They are served on the local socket and to a paired device whose grant manages
    // this host, they ask for host management and nothing else, and none asks a fresh owner
    // confirmation: grouping grants nothing.
    let machines = [
        ("machine.join", EffectClass::Write),
        ("machine.merge", EffectClass::Write),
        ("machine.split", EffectClass::Write),
    ];
    for (name, effect) in machines {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::HostAndEnvironment,
            "{name} changes one environment's own record"
        );
        assert_eq!(
            entry.ingress,
            &[ActorIngress::LocalIpc, ActorIngress::PairedDevice],
            "{name} is served on the local socket and to a paired device"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::HostManage)],
            "{name} asks for host management and nothing else"
        );
        assert_eq!(
            entry.resource_selectors,
            &[kr_protocol::authority::ResourceSelectorKind::Environment],
            "{name} names this environment and no session"
        );
        assert_eq!(
            entry.confirmation,
            ConfirmationRequirement::None,
            "{name} grants nothing, so it asks no confirmation"
        );
        assert_eq!(
            entry.freshness,
            FreshnessRequirement::ActionWindow,
            "{name} is a first admission under an action window"
        );
        assert_eq!(
            entry.idempotency,
            IdempotencyBehaviour::ActionDeduplicated,
            "{name} is de-duplicated by actor and action"
        );
    }

    // Section 25 makes invitations single use and has a recipient act on one, and section 23's
    // sharing row names no method that does. A recipient redeems the invitation it was given, from
    // a paired connection only: the invitation names the device that may, which no right in a grant
    // stands for, so the basis is resolved by the host from the invitation itself. It asks no
    // owner confirmation, because redeeming adds nothing the issuer did not already approve, and
    // its answer is the grant and no text of the session, so no history filter applies to it.
    let redemptions = [("grant.redeem", EffectClass::Write)];
    for (name, effect) in redemptions {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::Sharing,
            "{name} is a sharing method"
        );
        assert_eq!(
            entry.ingress,
            &[ActorIngress::PairedDevice],
            "{name} is the recipient's alone"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::basis(RequiredAuthority::InvitedDevice)],
            "{name} is answered only to the device the invitation names"
        );
        assert_eq!(
            entry.history_filter,
            HistoryFilter::NotApplicable,
            "{name} answers a grant and no session text"
        );
        assert_eq!(
            entry.confirmation,
            ConfirmationRequirement::None,
            "{name} adds nothing the issuer did not approve"
        );
        assert_eq!(
            entry.freshness,
            FreshnessRequirement::ActionWindow,
            "{name} is a first admission under an action window"
        );
        assert_eq!(
            entry.idempotency,
            IdempotencyBehaviour::ActionDeduplicated,
            "{name} is de-duplicated by actor and action"
        );
    }

    // A recipient is told, before it redeems, what it was offered and what it holds, from a paired
    // connection only. The device that asks is the one the connection authenticated as, so the
    // basis is the caller's own resources and no right in a grant stands for it; and the answer
    // names fields, never the text its issuer was shown, so no history filter applies.
    let held = [("grant.held", EffectClass::Read)];
    for (name, effect) in held {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::Sharing,
            "{name} is a sharing method"
        );
        assert_eq!(
            entry.ingress,
            &[ActorIngress::PairedDevice],
            "{name} is the recipient's alone"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::basis(RequiredAuthority::ResourceOwner)],
            "{name} is answered to the device about its own offers and shares"
        );
        assert_eq!(
            entry.history_filter,
            HistoryFilter::NotApplicable,
            "{name} answers named fields and no session text"
        );
        assert_eq!(
            entry.confirmation,
            ConfirmationRequirement::None,
            "{name} reads"
        );
    }

    // Section 18 lists transfer of control beside scoped invitations and delegation, section 23's
    // sharing row names no method that makes one, and a transfer is not a delegation: it moves who
    // holds a session, so the owner confirms it every time and the person at this machine asks for
    // it. A paired device is told what it was given and asks for nothing of the kind.
    let transfers = [("grant.transfer", EffectClass::Write)];
    for (name, effect) in transfers {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::Sharing,
            "{name} is a sharing method"
        );
        assert_eq!(
            entry.ingress,
            &[ActorIngress::LocalIpc],
            "{name} is the person at this machine's alone"
        );
        assert_eq!(
            entry.confirmation,
            ConfirmationRequirement::Always,
            "{name} changes who holds the session, so the owner confirms it every time"
        );
        assert_eq!(
            entry.freshness,
            FreshnessRequirement::ActionWindow,
            "{name} is a first admission under an action window"
        );
        assert_eq!(
            entry.idempotency,
            IdempotencyBehaviour::ActionDeduplicated,
            "{name} is de-duplicated by actor and action"
        );
    }

    // Section 25 requires the preview of a shared live screen to show the text itself. The daemon
    // holds no screen, so it asks the session's worker, as the owner at this machine, for the lines
    // a viewer holding the share's scope would first see. Nothing but the owner is served it: a
    // paired device that wants the screen attaches and is held to its grant's scope, and a method
    // that handed the text to a device would be a second way to see it.
    let previews = [("session.screen.preview", EffectClass::Read)];
    for (name, effect) in previews {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::Sessions,
            "{name} is a session read"
        );
        assert_eq!(
            entry.ingress,
            &[ActorIngress::LocalIpc],
            "{name} is the owner's alone"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::SessionView)],
            "{name} asks for session.view and nothing else"
        );
        assert_eq!(
            entry.history_filter,
            HistoryFilter::LiveViewOnly,
            "{name} shows the live screen and nothing behind it"
        );
    }

    // Section 15 ¶12 requires the provider and the selected context scope to be shown before voice
    // starts, and section 23's voice row names no read that can answer that: `voice.context` names
    // a voice session, and by the time `voice.start` answers, the metered provider session exists.
    // So this build adds one read that precedes both. It creates nothing, which is the whole point
    // of it, and it intersects the same voice grant every other voice method does.
    //
    // A call on the host owner's own provider key has no managed service for the phone to hold a
    // control socket to, so the host holds the provider's side channel and the phone reaches it
    // through two writes on the ordinary path: one for the heartbeat, the mute, the fixed sentences
    // for the model and the question whether a delegation was heard, and one that has the host
    // write the selected context. Both intersect the voice grant, as every voice method does.
    let voice = [
        ("voice.prepare", EffectClass::Read),
        ("voice.control", EffectClass::Write),
        ("voice.context.send", EffectClass::Write),
    ];
    for (name, effect) in voice {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(entry.group, MethodGroup::Voice, "{name} is a voice method");
        assert!(
            entry
                .required_rights
                .iter()
                .any(|required| matches!(required.authority, RequiredAuthority::VoiceGrant)),
            "{name} intersects a voice grant"
        );
    }

    // KR-REQ-10.05: an owner confirmation requested by the local owner can be approved from a
    // separately paired owner device, and that device has to be able to find the challenge and
    // the exact action it approves. Section 23's group names the request and the completion; the
    // listing is the read between them, open to local IPC and to devices holding host management.
    let owner = [(
        "owner.confirmation.pending",
        EffectClass::Read,
        ActionRight::HostManage,
    )];
    for (name, effect, right) in owner {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::OwnerConfirmation,
            "{name} is an owner-confirmation method"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(right)],
            "{name} is read by the owner and nobody else"
        );
        assert_eq!(
            entry.ingress,
            &[ActorIngress::LocalIpc, ActorIngress::PairedDevice],
            "{name} is never reachable from a session, a plugin or an unpaired peer"
        );
    }

    // Section 9 has an owner perform "an explicit authenticated retrust action" when this host's
    // clock cannot be trusted again from evidence, and section 23 names no method that performs
    // it. This build adds the one effect that spends the owner's confirmation of the clock. It is
    // served on the local socket and to a paired device whose grant manages this host, it asks for
    // host management, it always needs a fresh owner confirmation, and it is de-duplicated by
    // actor and action.
    let clock = [("host.clock.establish", EffectClass::Write)];
    for (name, effect) in clock {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::OwnerConfirmation,
            "{name} spends an owner confirmation"
        );
        assert_eq!(
            entry.ingress,
            &[ActorIngress::LocalIpc, ActorIngress::PairedDevice],
            "{name} is never reachable from a session, a plugin or an unpaired peer"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::HostManage)],
            "{name} asks for host management and nothing else"
        );
        assert_eq!(
            entry.confirmation,
            ConfirmationRequirement::Always,
            "{name} always needs a fresh owner confirmation"
        );
        assert_eq!(
            entry.freshness,
            FreshnessRequirement::ActionWindow,
            "{name} is a first admission under an action window"
        );
        assert_eq!(
            entry.idempotency,
            IdempotencyBehaviour::ActionDeduplicated,
            "{name} is de-duplicated by actor and action"
        );
    }

    // The owner enrols a security key as a presence signer, lists the signers and removes one.
    // Their rows are asserted in full beside the type of the key identifier they carry.
    let signers = [
        ("owner.signer.enrol", EffectClass::Write),
        ("owner.signer.list", EffectClass::Read),
        ("owner.signer.remove", EffectClass::Write),
    ];
    for (name, effect) in signers {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::OwnerConfirmation,
            "{name} belongs with the owner's confirmations"
        );
    }

    // Section 17 has a host opt into an organisation's policy and pin its signing authority, and
    // section 23 names no method that does it. The owner's enrolment is served on the local socket
    // alone, behind host management, and always needs a fresh owner confirmation naming the chain.
    // The list is read at both doors by a device that manages the host.
    let organisation = [
        ("organisation.enrol", EffectClass::Write),
        ("organisation.list", EffectClass::Read),
        ("organisation.policy.apply", EffectClass::Write),
        ("organisation.exclusive.set", EffectClass::Write),
        ("organisation.withdraw", EffectClass::Write),
        // The person at this machine confirms the policy a host found restored: the local socket
        // alone, behind host management, as the rest of the group.
        ("host.policy.confirm", EffectClass::Write),
    ];
    for (name, effect) in organisation {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        let expected_ingress: &[ActorIngress] = if name == "organisation.list" {
            &[ActorIngress::LocalIpc, ActorIngress::PairedDevice]
        } else {
            &[ActorIngress::LocalIpc]
        };
        assert_eq!(
            entry.ingress, expected_ingress,
            "{name} is never reachable from a session, a plugin or an unpaired peer"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::HostManage)],
            "{name} asks for host management and nothing else"
        );
        // Withdrawing restricts what the host answers to, and a list changes nothing. Turning
        // exclusive management on or off is the owner's, whichever way it goes. Applying an
        // organisation's policy is the organisation's own statement, under the keys the owner
        // confirmed when enrolling, and it never enlarges what the host allows without one.
        // Confirming a restored policy takes none: while its wait stands every owner device is
        // refused, so none could be spent, and the case below states why that is allowed.
        let expected_confirmation =
            if matches!(name, "organisation.enrol" | "organisation.exclusive.set") {
                ConfirmationRequirement::Always
            } else {
                ConfirmationRequirement::None
            };
        assert_eq!(
            entry.confirmation, expected_confirmation,
            "{name} asks for an owner confirmation where the group's rule says it does"
        );
    }

    // A member's device presents the lease its organisation signed for it, and nobody presents
    // for anyone else: the method is the device's own, over the paired door and the host's own
    // socket (where the host's local owner presents the lease signed for the host's own key),
    // behind its own key and no right of the grant, since a device whose grant needs a lease
    // cannot hold a right before it has one. It asks for no owner confirmation, because it only
    // ever narrows or renews what the organisation signed.
    let presenting = lookup("membership.present").expect("membership.present is in the registry");
    assert_eq!(presenting.effect, EffectClass::Write);
    assert_eq!(
        presenting.ingress,
        &[ActorIngress::LocalIpc, ActorIngress::PairedDevice]
    );
    assert_eq!(
        presenting.required_rights,
        &[RequiredRight::basis(RequiredAuthority::ResourceOwner)],
        "a device presents on its own standing, not on a right"
    );
    assert_eq!(presenting.confirmation, ConfirmationRequirement::None);
    assert!(
        matches!(presenting.idempotency, IdempotencyBehaviour::Keyed { .. }),
        "a repeat of a presentation is the same lease, decided again"
    );

    // No method in the group may reach a right that changes code or Git state. Section 23's rule
    // for this row is "no code mutation", and this is where that stops being a convention.
    for entry in REGISTRY
        .iter()
        .filter(|entry| entry.group == MethodGroup::ReviewAndAttention)
    {
        for right in entry.required_rights {
            let RequiredAuthority::Right { right } = right.authority else {
                continue;
            };
            assert!(
                !matches!(
                    right,
                    ActionRight::FilesApplyDiff
                        | ActionRight::ChangesetCreate
                        | ActionRight::ProjectCreate
                        | ActionRight::WorkspaceManage
                        | ActionRight::TerminalInput
                        | ActionRight::AgentApprovalRespond
                ),
                "{} would let a review method mutate code",
                entry.name
            );
        }
    }

    // Section 14 paragraph 5 puts filesystem authority in opened directory handles, and section 23
    // names a destination and remote-credential policy without naming the methods that maintain
    // one. These four are that policy's own surface: the owner lists what it has authorised,
    // authorises a directory, withdraws one, and binds a repository to the location it is read
    // through. All four are the owner's alone — they reach this host's filesystem authority, so
    // they are served on the local socket only and ask for host management — and the two that
    // enlarge what the host will do carry the owner's fresh confirmation.
    let policy = [
        ("project.location.list", EffectClass::Read, false),
        ("project.location.authorise", EffectClass::Write, true),
        ("project.location.withdraw", EffectClass::Write, false),
        ("project.location.attach", EffectClass::Write, true),
    ];
    for (name, effect, confirmed) in policy {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::ProjectRepositories,
            "{name} belongs to the project repositories group"
        );
        assert_eq!(
            entry.ingress,
            &[ActorIngress::LocalIpc],
            "{name} is the owner's alone"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::HostManage)],
            "{name} asks for host management and nothing else"
        );
        assert_eq!(
            entry.confirmation,
            if confirmed {
                ConfirmationRequirement::WhenEnlargingAuthority
            } else {
                ConfirmationRequirement::None
            },
            "{name} asks the owner to confirm exactly when it enlarges what this host will do"
        );
    }

    // Section 25 lets only an explicit authorised rearm give a causal chain whose budget ran out a
    // new one, and section 23's automation row names no method that does it. This build adds the
    // one effect. It is served on the local socket and to a paired device whose grant manages
    // automation, it asks for that right and nothing else, it needs no owner confirmation because
    // the right is the authorisation, and a repeat of it is answered from the chain's own state.
    let automation = [("workflow.rearm", EffectClass::Write)];
    for (name, effect) in automation {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::Automation,
            "{name} is an automation method"
        );
        assert_eq!(
            entry.ingress,
            &[ActorIngress::LocalIpc, ActorIngress::PairedDevice],
            "{name} is never reachable from a session, a plugin, a workflow or an unpaired peer"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::AutomationManage)],
            "{name} asks for the right to manage automation and nothing else"
        );
        assert_eq!(
            entry.confirmation,
            ConfirmationRequirement::None,
            "{name} is authorised by the right and asks for no confirmation"
        );
        assert_eq!(
            entry.freshness,
            FreshnessRequirement::ActionWindow,
            "{name} is a first admission under an action window"
        );
        assert!(
            matches!(entry.idempotency, IdempotencyBehaviour::Keyed { .. }),
            "a repeat of {name} is answered from the chain, not run again"
        );
    }

    // Section 11 ¶3 has the approval ledger retain the decoder and package hash, the original
    // source, the native request identifier, the offered decisions, the deadline and the resolution
    // state, and asks for the publisher and the original request details to be open to inspection.
    // Section 23's agent-state row names no read that answers that, so this build adds one. It reads
    // the session under `session.view` like the rest of the row, meets the history filter as a
    // named current resource, and is served on the local socket and to a paired device, whose
    // grant's history scope travels with the read to the worker that narrows the answer.
    let inspection = [("agent.approval.inspect", EffectClass::Read)];
    for (name, effect) in inspection {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(
            entry.group,
            MethodGroup::AgentState,
            "{name} is an agent-state read"
        );
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::SessionView)],
            "{name} asks for session.view and nothing else"
        );
        assert_eq!(
            entry.history_filter,
            HistoryFilter::NamedCurrentResources,
            "{name} meets the history filter as a named current resource"
        );
        assert_eq!(
            entry.ingress,
            &[ActorIngress::LocalIpc, ActorIngress::PairedDevice],
            "{name} is served on the local socket and to a paired device"
        );
    }

    // A phone that holds a session reaches it over its paired connection. `session.open` scopes a
    // paired connection to one session under one grant, or to the host alone, and is a paired
    // device's alone; the host alone needs no session, so it asks for session.view only when a
    // session is named. `agent.instances` is the part of a snapshot a view of an agent needs, and
    // carries none of the screen, so a grant without the live screen is served it.
    // This read lets clients distinguish slash commands from message completions.
    let phone = [
        (
            "agent.terminal_commands",
            EffectClass::Read,
            MethodGroup::AgentState,
        ),
        ("session.open", EffectClass::Read, MethodGroup::Sessions),
        (
            "agent.instances",
            EffectClass::Read,
            MethodGroup::StateRecovery,
        ),
        (
            "agent.conversation",
            EffectClass::Read,
            MethodGroup::StateRecovery,
        ),
        ("session.glance", EffectClass::Read, MethodGroup::Sessions),
    ];
    for (name, effect, group) in phone {
        let entry = lookup(name).unwrap_or_else(|| panic!("{name} is missing from the registry"));
        assert_eq!(entry.effect, effect, "{name} carries its own effect class");
        assert_eq!(entry.group, group, "{name} belongs to its own group");
    }
    assert_eq!(
        lookup("session.open").expect("listed").ingress,
        &[ActorIngress::PairedDevice],
        "only a paired device opens a connection for a session"
    );
    assert_eq!(
        lookup("session.open").expect("listed").required_rights,
        &[RequiredRight::basis(
            RequiredAuthority::PresentViewAuthority
        )],
        "an open asks for session.view when it names a session, and for nothing without one"
    );
    let instances = lookup("agent.instances").expect("listed");
    assert_eq!(
        instances.required_rights,
        &[RequiredRight::right(ActionRight::SessionView)],
        "the agents of a session are read under session.view"
    );
    assert_eq!(
        instances.ingress,
        &[ActorIngress::LocalIpc, ActorIngress::PairedDevice],
        "the agents are read at the local door and by a paired device, never by a workflow"
    );
    assert_eq!(
        instances.history_filter,
        HistoryFilter::GrantLowerBound,
        "what a view of the agents shows is narrowed to the grant's history"
    );

    // Whether a conversation is served is asked under the rights, the doors and the history bound
    // of the read of the agents, and before any capability exists.
    let conversation = lookup("agent.conversation").expect("listed");
    assert_eq!(conversation.required_rights, instances.required_rights);
    assert_eq!(conversation.ingress, instances.ingress);
    assert_eq!(conversation.history_filter, instances.history_filter);
    assert_eq!(
        conversation.resource_selectors,
        instances.resource_selectors
    );
    assert_eq!(conversation.effect, instances.effect);
    assert_eq!(
        conversation.capability, instances.capability,
        "the answer needs no capability, since it is asked before one exists"
    );

    // What each session of a phone's list is doing is read in one call, by a paired device alone:
    // no local caller, workflow or plugin has a door that decides it. It is read under
    // session.view, over the same selectors a session is created under, narrowed to the grant's
    // history, and it is decided as things stand when it answers.
    let glance = lookup("session.glance").expect("listed");
    assert_eq!(
        glance.ingress,
        &[ActorIngress::PairedDevice],
        "only a paired device reads the glance"
    );
    assert_eq!(
        glance.required_rights,
        &[RequiredRight::right(ActionRight::SessionView)],
        "the glance is read under session.view and nothing else"
    );
    assert_eq!(
        glance.resource_selectors,
        lookup("session.create").expect("listed").resource_selectors,
        "a session and an environment are the selectors the glance is decided under"
    );
    assert_eq!(glance.history_filter, HistoryFilter::GrantLowerBound);
    assert_eq!(glance.freshness, FreshnessRequirement::CurrentAuthority);
    assert_eq!(glance.capability, instances.capability);

    // The launch surface is a read under session.view, so a viewer who may not type reads the same
    // state as one who may. It shows what the live screen shows and no more.
    let launch_surface = lookup("shell.launch.surface").expect("listed");
    assert_eq!(launch_surface.effect, EffectClass::Read);
    assert_eq!(launch_surface.group, MethodGroup::ShellLaunch);
    assert_eq!(
        launch_surface.required_rights,
        &[RequiredRight::right(ActionRight::SessionView)],
        "the launch surface is read under session.view and nothing else"
    );
    assert_eq!(
        launch_surface.ingress,
        &[ActorIngress::LocalIpc, ActorIngress::PairedDevice],
        "the launch surface is read at the local door and by a paired device"
    );
    assert_eq!(
        launch_surface.history_filter,
        HistoryFilter::LiveViewOnly,
        "the launch surface shows what the live screen shows"
    );

    // The launch commands a host saves are listed under host.manage, by the local owner and by a paired
    // device that may manage the host; they are saved and removed at the local door alone, so no
    // paired device, workflow or plugin can change one, and each change names the revision it was
    // decided from.
    let launch_commands = [
        "shell.launch.commands.list",
        "shell.launch.commands.save",
        "shell.launch.commands.remove",
    ];
    for name in launch_commands {
        let entry = lookup(name).expect("listed");
        assert_eq!(entry.group, MethodGroup::ShellLaunch, "{name}");
        assert_eq!(
            entry.required_rights,
            &[RequiredRight::right(ActionRight::HostManage)],
            "{name} is under host.manage and nothing else, with no session.view path"
        );
        assert_eq!(entry.history_filter, HistoryFilter::NotApplicable, "{name}");
    }
    assert_eq!(
        lookup("shell.launch.commands.list").expect("listed").effect,
        EffectClass::Read
    );
    assert_eq!(
        lookup("shell.launch.commands.list")
            .expect("listed")
            .ingress,
        &[ActorIngress::LocalIpc, ActorIngress::PairedDevice],
        "the list is read at the local door and by a paired device that may manage the host"
    );
    for name in ["shell.launch.commands.save", "shell.launch.commands.remove"] {
        let entry = lookup(name).expect("listed");
        assert_eq!(entry.effect, EffectClass::Write, "{name}");
        assert_eq!(
            entry.ingress,
            &[ActorIngress::LocalIpc],
            "{name} is made at the local door alone: a paired device, a workflow and a plugin are refused"
        );
        assert!(
            matches!(
                entry.idempotency,
                IdempotencyBehaviour::CompareAndSwap { .. }
            ),
            "{name} names the revision it was decided from"
        );
    }

    // Methods section 23's table does not list: the local owner's read of what the host made of a
    // suite's test reports, of the processes a session's worker recorded, and of how a command of a
    // session ended.
    let test_reports = [
        "changeset.test_reports",
        "session.processes",
        "session.external.start",
        "session.command.result",
    ];
    for name in test_reports {
        assert!(
            lookup(name).is_some(),
            "{name} is missing from the registry"
        );
    }

    // One method section 23's table does not list: the read by which a paired device learns which
    // data streams the host takes from it, before it begins an upload.
    let streams = ["transfer.streams"];
    for name in streams {
        assert!(
            lookup(name).is_some(),
            "{name} is missing from the registry"
        );
    }

    // The terminal reports its search path. A paired owner can set up a program found there.
    let agent_programs = [
        "host.search_path.report",
        "host.agent_programs.list",
        "plugin.setup",
    ];
    for name in agent_programs {
        assert!(
            lookup(name).is_some(),
            "{name} is missing from the registry"
        );
    }

    // Two methods section 23's table does not list: the owner's phone begins the copy of an offered
    // file and acknowledges it.
    let offers = ["offer.begin", "offer.acknowledge"];
    for name in offers {
        assert!(
            lookup(name).is_some(),
            "{name} is missing from the registry"
        );
    }

    assert_eq!(
        REGISTRY.len(),
        required.len()
            + added.len()
            + attention.len()
            + environments.len()
            + delivery.len()
            + privacy.len()
            + account.len()
            + backup.len()
            + updates.len()
            + descriptions.len()
            + checks.len()
            + machines.len()
            + redemptions.len()
            + held.len()
            + transfers.len()
            + previews.len()
            + policy.len()
            + voice.len()
            + owner.len()
            + clock.len()
            + signers.len()
            + organisation.len()
            + automation.len()
            + 1
            + inspection.len()
            + phone.len()
            + test_reports.len()
            + streams.len()
            + agent_programs.len()
            + offers.len()
            + launch_commands.len()
            // `backup.checkpoint`, which its own case asserts: a paired device reads it.
            + 1
            // `draft.read` has its own owner and ingress check below.
            + 1
            // `session.images`, which its own case asserts: a paired device lists a session's
            // images.
            + 1
            // `input.paste_path`, which its own case asserts: a paired device asks the host to
            // paste the path of one of its files into a terminal.
            + 1
            + 1
            // The owner reads the current bindings and the exact paste settlement.
            + 1,
        "the registry holds the required methods and the named additions"
    );
}

#[test]
fn draft_clear_metadata_is_a_read_only_for_the_drafts_own_principal() {
    let entry = Method::DraftRead.entry();
    assert_eq!(entry.name, "draft.read");
    assert_eq!(entry.effect, EffectClass::Read);
    assert_eq!(entry.group, MethodGroup::DraftsAndMedia);
    assert_eq!(
        entry.ingress,
        &[ActorIngress::LocalIpc, ActorIngress::PairedDevice]
    );
    assert_eq!(
        entry.required_rights,
        &[RequiredRight::basis(RequiredAuthority::ResourceOwner)]
    );
    assert_eq!(
        entry.resource_selectors,
        &[kr_protocol::authority::ResourceSelectorKind::Draft]
    );
    assert_eq!(entry.history_filter, HistoryFilter::NotApplicable);
    assert_eq!(entry.freshness, FreshnessRequirement::CurrentAuthority);
    assert_eq!(entry.idempotency, IdempotencyBehaviour::IdempotentRead);
    assert_eq!(entry.confirmation, ConfirmationRequirement::None);
}

/// A paired device, and only one, asks the host to paste a file's path: it holds the input lease
/// and owns the draft, and a local caller cannot make it.
#[test]
fn pasting_a_files_path_is_a_paired_device_action_under_the_input_lease() {
    let entry = lookup("input.paste_path").expect("listed");
    assert_eq!(entry.ingress, &[ActorIngress::PairedDevice]);
    assert_eq!(entry.effect, EffectClass::Write);
    assert_eq!(entry.freshness, FreshnessRequirement::ActionWindow);
    assert_eq!(
        entry.required_rights,
        &[
            RequiredRight::right(ActionRight::TerminalInput),
            RequiredRight::basis(RequiredAuthority::ResourceOwner),
        ]
    );
}

#[test]
fn paste_settlement_is_a_current_owner_read_on_the_paired_link() {
    use kr_protocol::authority::ResourceSelectorKind::{Action, Draft, Session, Transfer};
    let entry = Method::InputPasteRead.entry();
    assert_eq!(entry.name, "input.paste_read");
    assert_eq!(entry.ingress, &[ActorIngress::PairedDevice]);
    assert_eq!(entry.effect, EffectClass::Read);
    assert_eq!(entry.freshness, FreshnessRequirement::CurrentAuthority);
    assert_eq!(entry.history_filter, HistoryFilter::GrantLowerBound);
    assert_eq!(entry.idempotency, IdempotencyBehaviour::IdempotentRead);
    assert_eq!(
        entry.resource_selectors,
        &[Session, Draft, Transfer, Action]
    );
    assert_eq!(
        entry.required_rights,
        &[
            RequiredRight::basis(RequiredAuthority::ResourceOwner),
            RequiredRight::basis(RequiredAuthority::PresentViewAuthority),
        ]
    );
}

/// KR-REQ-23.53: an unlisted method is denied.
#[test]
fn anything_unlisted_is_denied() {
    for name in [
        "host.shutdown",
        "session.evict",
        "terminal.input",
        "",
        "AGENT.PROMPT.SUBMIT",
    ] {
        assert!(lookup(name).is_none(), "{name} must not be listed");
        assert_eq!(
            decide(name, MethodVersion::V1, ActorIngress::PairedDevice),
            AuthorityDecision::Denied(DenialReason::UnlistedMethod)
        );
    }
    assert_eq!(
        DenialReason::UnlistedMethod.error_code(),
        ErrorCode::PermissionDenied
    );
}

#[test]
fn an_unsupported_method_version_is_a_schema_failure() {
    let decision = decide("host.info", MethodVersion(2), ActorIngress::PairedDevice);
    assert_eq!(
        decision,
        AuthorityDecision::Denied(DenialReason::UnsupportedVersion {
            supported: MethodVersion::V1
        })
    );
    assert_eq!(
        DenialReason::UnsupportedVersion {
            supported: MethodVersion::V1
        }
        .error_code(),
        ErrorCode::UnsupportedSchema
    );
}

/// KR-REQ-23.31: the question-source methods are reachable over private IPC only.
#[test]
fn private_ipc_groups_are_unreachable_from_the_network_or_a_plugin() {
    for entry in REGISTRY {
        if matches!(
            entry.group,
            MethodGroup::RootIntegration | MethodGroup::QuestionSource
        ) {
            assert_eq!(
                entry.ingress,
                &[ActorIngress::LocalIpc],
                "{} must be private IPC only",
                entry.name
            );
        }
        assert!(
            !entry.permits_ingress(ActorIngress::Plugin),
            "{} must not be reachable from the plugin runtime; plugin effects carry their own \
             authority entries",
            entry.name
        );
    }
    for name in [
        "root.editor.enter",
        "root.editor.leave",
        "root.editor.fence",
        "root.eof.detach",
        "root.command.accepted",
        "question.create",
        "question.read_own",
        "question.cancel_own",
        "alert.create",
        "agent.signal.set",
        "item.create",
    ] {
        let entry = lookup(name).expect("listed");
        assert_eq!(
            decide(name, MethodVersion::V1, ActorIngress::PairedDevice),
            AuthorityDecision::Denied(DenialReason::ForbiddenIngress {
                ingress: ActorIngress::PairedDevice
            }),
            "{name} must reject a network caller"
        );
        assert!(entry.permits_ingress(ActorIngress::LocalIpc));
    }
}

/// KR-REQ-23.19, KR-REQ-10.39: an unpaired peer reaches `pair.redeem`, `pair.finish` and
/// `pair.status` and nothing else.
#[test]
fn only_the_pre_authorisation_pairing_surface_accepts_an_unpaired_peer() {
    let open: Vec<&str> = REGISTRY
        .iter()
        .filter(|entry| entry.permits_ingress(ActorIngress::UnpairedPeer))
        .map(|entry| entry.name)
        .collect();
    assert_eq!(open, ["pair.redeem", "pair.finish", "pair.status"]);
}

#[test]
fn reads_and_writes_carry_the_freshness_and_idempotency_their_class_requires() {
    for entry in REGISTRY {
        match entry.effect {
            EffectClass::Read => {
                assert!(
                    matches!(
                        entry.idempotency,
                        IdempotencyBehaviour::IdempotentRead | IdempotencyBehaviour::Keyed { .. }
                    ),
                    "{}: a read is idempotent",
                    entry.name
                );
                assert!(
                    matches!(
                        entry.freshness,
                        FreshnessRequirement::CurrentAuthority
                            | FreshnessRequirement::InvitationDeadline
                            | FreshnessRequirement::ServiceCredential
                    ),
                    "{}: a read does not carry an action window",
                    entry.name
                );
                assert_eq!(
                    entry.confirmation,
                    ConfirmationRequirement::None,
                    "{}: a read never requires owner confirmation",
                    entry.name
                );
            }
            EffectClass::Write => {
                assert!(
                    !matches!(entry.idempotency, IdempotencyBehaviour::IdempotentRead),
                    "{}: a write is not an idempotent read",
                    entry.name
                );
                assert!(
                    matches!(
                        entry.freshness,
                        FreshnessRequirement::ActionWindow
                            | FreshnessRequirement::InputLease
                            | FreshnessRequirement::InvitationDeadline
                            | FreshnessRequirement::ServiceCredential
                    ),
                    "{}: a write carries a freshness context",
                    entry.name
                );
            }
        }
    }
}

#[test]
fn only_raw_input_uses_the_ordered_stream_contract() {
    let streamed: Vec<&str> = REGISTRY
        .iter()
        .filter(|entry| matches!(entry.idempotency, IdempotencyBehaviour::OrderedStream))
        .map(|entry| entry.name)
        .collect();
    assert_eq!(streamed, ["input.write"]);
    let entry = lookup("input.write").expect("listed");
    assert_eq!(entry.freshness, FreshnessRequirement::InputLease);
}

#[test]
fn history_bearing_reads_apply_the_grant_filter() {
    for name in [
        "session.read",
        "session.command.result",
        "session.describe",
        "agent.snapshot",
        "events.subscribe",
        "events.snapshot",
        "history.page",
        "diff.read",
        "changeset.read",
        "review.read",
        "attention.read",
        "download.begin",
        "download.chunk",
        "voice.context",
    ] {
        let entry = lookup(name).expect("listed");
        assert_eq!(
            entry.history_filter,
            HistoryFilter::GrantLowerBound,
            "{name} must apply the shared history filter"
        );
    }
    assert_eq!(
        lookup("session.attach").expect("listed").history_filter,
        HistoryFilter::LiveViewOnly
    );
    assert_eq!(
        lookup("question.read").expect("listed").history_filter,
        HistoryFilter::NamedCurrentResources
    );
}

/// KR-REQ-10.51: the two methods that resolve a question show the question in their result, so
/// they state the rule that governs a question: its history bound, or a grant that names it while
/// it is open. Answering still needs `question.respond` and nothing else.
#[test]
fn resolving_a_question_applies_the_named_resource_rule_and_needs_only_the_respond_right() {
    for name in ["question.answer", "question.cancel"] {
        let entry = lookup(name).expect("listed");
        assert_eq!(
            entry.history_filter,
            HistoryFilter::NamedCurrentResources,
            "{name} shows a question and must apply the shared history filter to it"
        );
        let rights: Vec<ActionRight> = entry.unconditional_rights().collect();
        assert_eq!(rights, vec![ActionRight::QuestionRespond], "{name}");
        assert!(
            entry
                .required_rights
                .iter()
                .all(|required| matches!(required.authority, RequiredAuthority::Right { .. })),
            "{name} needs no basis beside its right"
        );
    }
}

#[test]
fn every_entry_that_names_a_capability_names_a_revision() {
    for entry in REGISTRY {
        if let CapabilityRequirement::Required { capability_id, .. } = entry.capability {
            assert!(
                !capability_id.is_empty(),
                "{}: capability id is empty",
                entry.name
            );
        }
    }
}

/// KR-REQ-23.26: `pair.status` answers the candidate's transcript or the issuing owner, and no
/// other conditional right exists.
#[test]
fn every_conditional_right_is_one_the_specification_states() {
    let conditional: Vec<(&str, RightCondition)> = REGISTRY
        .iter()
        .flat_map(|entry| {
            entry
                .required_rights
                .iter()
                .filter(|required| required.when != RightCondition::Always)
                .map(move |required| (entry.name, required.when))
        })
        .collect();
    assert_eq!(
        conditional,
        [
            // Either the candidate's transcript proof or the issuing owner's context.
            ("pair.status", RightCondition::CandidateEndpoint),
            ("pair.status", RightCondition::IssuingOwner),
            // A geometry claim needs terminal.geometry; observing does not.
            ("session.attach", RightCondition::GeometryClaim),
            ("attachment.configure", RightCondition::GeometryClaim),
            // Own undispatched intent, or explicit host-owner authority.
            ("action.cancel", RightCondition::OwnSubject),
            ("action.cancel", RightCondition::OtherActor),
            // A device may broaden its own voice grant; another device's needs host.manage.
            ("voice.grant", RightCondition::OwnSubject),
            ("voice.grant", RightCondition::OtherActor),
        ]
    );
}

#[test]
fn a_conditional_pair_is_a_choice_and_not_an_intersection() {
    // OwnSubject and OtherActor are mutually exclusive, so exactly one branch applies to any
    // request. An entry that lists one must list the other, otherwise one case is unauthorised.
    for entry in REGISTRY {
        let has_own = entry
            .required_rights
            .iter()
            .any(|required| required.when == RightCondition::OwnSubject);
        let has_other = entry
            .required_rights
            .iter()
            .any(|required| required.when == RightCondition::OtherActor);
        assert_eq!(has_own, has_other, "{}: one branch is missing", entry.name);

        let has_candidate = entry
            .required_rights
            .iter()
            .any(|required| required.when == RightCondition::CandidateEndpoint);
        let has_issuer = entry
            .required_rights
            .iter()
            .any(|required| required.when == RightCondition::IssuingOwner);
        assert_eq!(
            has_candidate, has_issuer,
            "{}: one pairing branch is missing",
            entry.name
        );
    }
}

#[test]
fn reading_a_retained_receipt_needs_present_view_authority() {
    // Owning an action identifier is not permission to read what the receipt exposes. The
    // requirement resolves against the subject the receipt names, so a receipt for a host effect
    // such as device.revoke is reachable under host scope rather than under session.view.
    let entry = lookup("action.read").expect("listed");
    assert!(
        entry
            .required_rights
            .iter()
            .any(|required| matches!(required.authority, RequiredAuthority::PresentViewAuthority)),
        "action.read must require present view authority"
    );
    assert!(
        !entry
            .unconditional_rights()
            .any(|right| right == ActionRight::SessionView),
        "a receipt for a host effect has no session to view"
    );
    assert!(
        entry
            .resource_selectors
            .contains(&kr_protocol::authority::ResourceSelectorKind::Environment),
        "the subject may be an environment rather than a session"
    );
    assert_eq!(entry.history_filter, HistoryFilter::GrantLowerBound);
}

#[test]
fn sharing_needs_issuer_or_delegation_authority() {
    for name in [
        "grant.create",
        "grant.revoke",
        "grant.list",
        "grant.transfer",
    ] {
        let entry = lookup(name).expect("listed");
        assert!(
            entry
                .required_rights
                .iter()
                .any(|required| matches!(required.authority, RequiredAuthority::IssuerDelegation)),
            "{name} must require issuer or delegation authority over the grant itself"
        );
    }
}

/// KR-REQ-23.33: installing and removing agent tools needs host-owner authority.
#[test]
fn host_management_methods_require_the_host_manage_right() {
    for name in [
        "device.list",
        "device.revoke",
        "catalogue.add",
        "catalogue.sync",
        "catalogue.pin",
        "catalogue.remove",
        "plugin.setup",
        "plugin.install",
        "plugin.remove",
        "plugin.pin",
        "plugin.enable",
        "plugin.disable",
        "plugin.grant",
        "agent_tools.install",
        "agent_tools.install_user",
        "agent_tools.remove",
        "machine.join",
        "machine.merge",
        "machine.split",
        "organisation.enrol",
        "organisation.list",
        "organisation.policy.apply",
        "organisation.exclusive.set",
        "organisation.withdraw",
        "owner.signer.enrol",
        "owner.signer.list",
        "owner.signer.remove",
    ] {
        let entry = lookup(name).expect("listed");
        assert!(
            entry
                .unconditional_rights()
                .any(|right| right == ActionRight::HostManage),
            "{name} must require host.manage"
        );
    }
}

/// KR-REQ-10.05, KR-REQ-10.08: issuing an invitation and confirming a device always need a fresh
/// owner confirmation; revocation, restriction and stopping never do.
#[test]
fn owner_confirmation_covers_the_sensitive_operations() {
    for name in [
        "pair.invite",
        "pair.confirm",
        "catalogue.add",
        "plugin.grant",
        "owner.confirmation.complete",
        "grant.transfer",
        "organisation.enrol",
        "organisation.exclusive.set",
        "owner.signer.enrol",
    ] {
        assert_eq!(
            lookup(name).expect("listed").confirmation,
            ConfirmationRequirement::Always,
            "{name} always needs a fresh owner confirmation"
        );
    }
    for name in [
        "grant.create",
        "catalogue.sync",
        "plugin.install",
        "workflow.install",
        "voice.grant",
    ] {
        assert_eq!(
            lookup(name).expect("listed").confirmation,
            ConfirmationRequirement::WhenEnlargingAuthority,
            "{name} needs confirmation when it enlarges authority"
        );
    }
    // Revocation and restriction never need a rights-enlarging confirmation.
    for name in [
        "device.revoke",
        "grant.revoke",
        "session.close",
        "action.cancel",
        "organisation.withdraw",
    ] {
        assert_eq!(
            lookup(name).expect("listed").confirmation,
            ConfirmationRequirement::None,
            "{name} must not require a new confirmation"
        );
    }
}

#[test]
fn service_methods_use_a_service_credential() {
    for entry in REGISTRY {
        if entry.group == MethodGroup::Services {
            assert_eq!(
                entry.ingress,
                &[ActorIngress::ServiceClient],
                "{}",
                entry.name
            );
            assert_eq!(entry.freshness, FreshnessRequirement::ServiceCredential);
            assert!(
                entry.required_rights.iter().any(|required| matches!(
                    required.authority,
                    RequiredAuthority::ServiceCredential
                )),
                "{}: a service method presents a service credential",
                entry.name
            );
            if entry.name.starts_with("storage.") {
                assert!(
                    entry.required_rights.iter().any(|required| matches!(
                        required.authority,
                        RequiredAuthority::AccountToken
                    )),
                    "{}: managed storage belongs to an account, which presents its token beside the credential",
                    entry.name
                );
            }
        }
    }

    assert!(
        matches!(
            lookup("storage.retention.set").expect("listed").idempotency,
            IdempotencyBehaviour::CompareAndSwap { .. }
        ),
        "a retention change is decided against the revision the caller read"
    );
}

#[test]
fn voice_methods_require_a_voice_grant() {
    for name in [
        "voice.prepare",
        "voice.start",
        "voice.stop",
        "voice.delegate",
        "voice.context",
        "voice.control",
        "voice.context.send",
    ] {
        let entry = lookup(name).expect("listed");
        assert!(
            entry
                .required_rights
                .iter()
                .any(|required| matches!(required.authority, RequiredAuthority::VoiceGrant)),
            "{name} must intersect a voice grant"
        );
    }
}

#[test]
fn a_listed_method_on_a_permitted_ingress_resolves_to_its_entry() {
    let decision = decide(
        "session.read",
        MethodVersion::V1,
        ActorIngress::PairedDevice,
    );
    match decision {
        AuthorityDecision::Listed(entry) => {
            assert_eq!(entry.method, Method::SessionRead);
            assert_eq!(entry.effect, EffectClass::Read);
        }
        AuthorityDecision::Denied(reason) => panic!("unexpected denial: {reason:?}"),
    }
}

/// KR-REQ-23.26: `pair.invite` is reachable over local IPC only, under host-management authority
/// and a fresh owner confirmation every time, and every other ingress is refused it.
#[test]
fn an_invitation_is_issued_over_local_ipc_only() {
    let entry = lookup("pair.invite").expect("listed");
    assert_eq!(entry.ingress, &[ActorIngress::LocalIpc]);
    assert_eq!(entry.confirmation, ConfirmationRequirement::Always);
    assert!(
        entry
            .unconditional_rights()
            .any(|right| right == ActionRight::HostManage)
    );
    for ingress in [
        ActorIngress::PairedDevice,
        ActorIngress::UnpairedPeer,
        ActorIngress::Workflow,
        ActorIngress::Plugin,
        ActorIngress::ServiceClient,
    ] {
        assert_eq!(
            decide("pair.invite", MethodVersion::V1, ingress),
            AuthorityDecision::Denied(DenialReason::ForbiddenIngress { ingress }),
            "{ingress:?} cannot issue an invitation"
        );
    }
}

/// KR-REQ-24.15: the person at this machine ends the wait that a restored policy puts on every
/// remote grant, on the local socket alone and behind host management.
///
/// It takes no owner confirmation, which is a stated exception to the rule that a rights-enlarging
/// owner operation does. While the wait stands the host refuses every owner device, so no
/// confirmation a device signs could be spent, and a confirmation for it would be a new subject of
/// an existing type. It ends a refusal the host raised against itself and changes no policy, and
/// code already running under the user's account can remove the record of the wait and start the
/// daemon again. It is a method of recovery, so a host that is exclusively organisation-managed
/// serves it to its local owner whose lease has lapsed, which may be what the restore lost.
#[test]
fn the_confirmation_of_a_restored_policy_is_the_person_at_the_machines_alone() {
    let entry = lookup("host.policy.confirm").expect("host.policy.confirm is in the registry");
    assert_eq!(entry.effect, EffectClass::Write);
    assert_eq!(entry.ingress, &[ActorIngress::LocalIpc]);
    assert_eq!(
        entry.required_rights,
        &[RequiredRight::right(ActionRight::HostManage)]
    );
    assert_eq!(entry.confirmation, ConfirmationRequirement::None);
    assert!(
        kr_protocol::method::LOCAL_RECOVERY.contains(&Method::HostPolicyConfirm),
        "a local owner with no live lease can still end the wait"
    );
    for ingress in [
        ActorIngress::PairedDevice,
        ActorIngress::UnpairedPeer,
        ActorIngress::Workflow,
        ActorIngress::Plugin,
        ActorIngress::ServiceClient,
    ] {
        assert_eq!(
            decide("host.policy.confirm", MethodVersion::V1, ingress),
            AuthorityDecision::Denied(DenialReason::ForbiddenIngress { ingress }),
            "{ingress:?} cannot confirm a restored policy"
        );
    }
}

/// A stop of the control daemon is asked on the host account's own local socket and behind host
/// management, and the protocol gives no other ingress a way to ask for it.
///
/// It asks for no confirmation: the request is the account's own, and the protocol claims no more
/// than that no device, paired party, plugin or workflow method can send it. It is a method of
/// recovery, so a host that is exclusively organisation-managed serves it on the host account's own
/// socket while the local owner's membership lease has lapsed, since a daemon that has to be
/// restarted may be what the lapse left behind.
#[test]
fn the_stop_of_a_daemon_is_asked_on_the_local_socket_alone() {
    let entry = lookup("host.stop").expect("host.stop is in the registry");
    assert_eq!(entry.effect, EffectClass::Write);
    assert_eq!(entry.group, MethodGroup::HostAndEnvironment);
    assert_eq!(entry.ingress, &[ActorIngress::LocalIpc]);
    assert_eq!(
        entry.required_rights,
        &[RequiredRight::right(ActionRight::HostManage)]
    );
    assert_eq!(entry.confirmation, ConfirmationRequirement::None);
    assert!(
        kr_protocol::method::LOCAL_RECOVERY.contains(&Method::HostStop),
        "a stop is served on the host account's own socket while the local owner's membership \
         lease has lapsed"
    );
    assert_eq!(
        kr_protocol::method::local_hold(Method::HostStop),
        kr_protocol::method::LocalHold::Free
    );
    for ingress in [
        ActorIngress::PairedDevice,
        ActorIngress::UnpairedPeer,
        ActorIngress::Workflow,
        ActorIngress::Plugin,
        ActorIngress::ServiceClient,
    ] {
        assert_eq!(
            decide("host.stop", MethodVersion::V1, ingress),
            AuthorityDecision::Denied(DenialReason::ForbiddenIngress { ingress }),
            "{ingress:?} cannot stop the daemon"
        );
    }
}

/// KR-REQ-25.06: the names a suite's tool wrote in its test reports are the local owner's to read.
/// A paired device and a workflow are refused the read by the table, so no route of theirs has to
/// narrow it.
#[test]
fn the_test_reports_of_a_version_are_read_at_the_host_and_nowhere_else() {
    let name = "changeset.test_reports";
    let entry = lookup(name).expect("the method is in the registry");
    assert_eq!(entry.effect, EffectClass::Read);
    assert_eq!(entry.ingress, &[ActorIngress::LocalIpc]);
    for ingress in [ActorIngress::PairedDevice, ActorIngress::Workflow] {
        assert!(
            matches!(
                decide(name, MethodVersion::V1, ingress),
                AuthorityDecision::Denied(DenialReason::ForbiddenIngress { .. })
            ),
            "{ingress:?} is refused"
        );
    }
}

/// KR-REQ-25.06: the processes a session's worker recorded are the local owner's to read. A paired
/// device and a workflow are refused the read by the table, so no route of theirs has to narrow it.
#[test]
fn the_processes_of_a_session_are_read_at_the_host_and_nowhere_else() {
    let name = "session.processes";
    let entry = lookup(name).expect("the method is in the registry");
    assert_eq!(entry.effect, EffectClass::Read);
    assert_eq!(entry.ingress, &[ActorIngress::LocalIpc]);
    for ingress in [ActorIngress::PairedDevice, ActorIngress::Workflow] {
        assert!(
            matches!(
                decide(name, MethodVersion::V1, ingress),
                AuthorityDecision::Denied(DenialReason::ForbiddenIngress { .. })
            ),
            "{ingress:?} is refused"
        );
    }
}

/// The end of a command of a session is read at the host and nowhere else. A paired device and a
/// workflow are refused by the table, so no route of theirs has to narrow it; the right to view the
/// session and a history that reaches the whole session are what a local caller under a grant needs.
#[test]
fn the_end_of_a_command_is_read_at_the_host_and_nowhere_else() {
    let name = "session.command.result";
    let entry = lookup(name).expect("the method is in the registry");
    assert_eq!(entry.effect, EffectClass::Read);
    assert_eq!(entry.ingress, &[ActorIngress::LocalIpc]);
    assert_eq!(entry.history_filter, HistoryFilter::GrantLowerBound);
    assert!(
        entry.required_rights.iter().any(|required| {
            required.when == RightCondition::Always
                && required.authority
                    == RequiredAuthority::Right {
                        right: ActionRight::SessionView,
                    }
        }),
        "the right to view the session is always required"
    );
    for ingress in [ActorIngress::PairedDevice, ActorIngress::Workflow] {
        assert!(
            matches!(
                decide(name, MethodVersion::V1, ingress),
                AuthorityDecision::Denied(DenialReason::ForbiddenIngress { .. })
            ),
            "{ingress:?} is refused"
        );
    }
}

/// `backup.checkpoint` is the one backup method a paired device reaches: an owner device reads
/// the host's newest accepted backup generation, and no local caller does. It asks for host
/// management over the host itself, is decided on the current authority, and changes nothing.
#[test]
fn the_backup_checkpoint_is_a_read_for_a_paired_owner_device_alone() {
    let Some(entry) = lookup("backup.checkpoint") else {
        panic!("backup.checkpoint is missing from the registry");
    };
    assert_eq!(entry.effect, EffectClass::Read);
    assert_eq!(entry.group, MethodGroup::HostAndEnvironment);
    assert_eq!(
        entry.ingress,
        &[ActorIngress::PairedDevice],
        "a paired device reads it and the local socket does not serve it"
    );
    assert_eq!(
        entry.required_rights,
        &[RequiredRight::right(ActionRight::HostManage)],
        "it asks for host management and nothing else"
    );
    assert_eq!(
        entry.resource_selectors,
        &[kr_protocol::authority::ResourceSelectorKind::Host]
    );
    assert_eq!(entry.freshness, FreshnessRequirement::CurrentAuthority);
    assert_eq!(entry.confirmation, ConfirmationRequirement::None);
    assert_eq!(entry.idempotency, IdempotencyBehaviour::IdempotentRead);
    assert_eq!(entry.history_filter, HistoryFilter::NotApplicable);
    assert_eq!(entry.capability, CapabilityRequirement::None);
    assert_eq!(
        decide("backup.checkpoint", entry.version, ActorIngress::LocalIpc),
        AuthorityDecision::Denied(DenialReason::ForbiddenIngress {
            ingress: ActorIngress::LocalIpc
        }),
        "the local socket is refused whatever it holds"
    );
}

/// KR-REQ-07.63: a program started outside the session's job is requested by the local owner at the
/// host and by nobody else, and the request is a write that needs the owner's host right. A paired
/// device and a workflow are refused by the table, so no route of theirs has to narrow it.
#[test]
fn an_external_resource_is_started_by_the_local_owner_and_nobody_else() {
    let name = "session.external.start";
    let entry = lookup(name).expect("the method is in the registry");
    assert_eq!(entry.effect, EffectClass::Write);
    assert_eq!(entry.ingress, &[ActorIngress::LocalIpc]);
    assert_eq!(
        entry.required_rights,
        &[RequiredRight::right(ActionRight::HostManage)],
        "the owner's host right is the one it needs"
    );
    assert_eq!(entry.idempotency, IdempotencyBehaviour::ActionDeduplicated);
    for ingress in [ActorIngress::PairedDevice, ActorIngress::Workflow] {
        assert!(
            matches!(
                decide(name, MethodVersion::V1, ingress),
                AuthorityDecision::Denied(DenialReason::ForbiddenIngress { .. })
            ),
            "{ingress:?} is refused"
        );
    }
}

/// `session.images` lists the images a session's prompts carried. Only a paired device reaches it:
/// it asks for the session view and the right to read files over the named session, is bound by
/// the grant's history, is decided on the current authority, and changes nothing.
#[test]
fn the_session_image_list_is_a_read_for_a_paired_device_that_holds_the_view_and_the_files() {
    let Some(entry) = lookup("session.images") else {
        panic!("session.images is missing from the registry");
    };
    assert_eq!(entry.effect, EffectClass::Read);
    assert_eq!(entry.group, MethodGroup::DraftsAndMedia);
    assert_eq!(
        entry.ingress,
        &[ActorIngress::PairedDevice],
        "a paired device reads it and the local socket does not serve it"
    );
    assert_eq!(
        entry.required_rights,
        &[
            RequiredRight::right(ActionRight::SessionView),
            RequiredRight::right(ActionRight::FilesRead)
        ],
        "it asks for the session view and for reading files, and for nothing else"
    );
    assert_eq!(
        entry.resource_selectors,
        &[
            kr_protocol::authority::ResourceSelectorKind::Environment,
            kr_protocol::authority::ResourceSelectorKind::Session
        ]
    );
    assert_eq!(entry.history_filter, HistoryFilter::GrantLowerBound);
    assert_eq!(entry.freshness, FreshnessRequirement::CurrentAuthority);
    assert_eq!(entry.confirmation, ConfirmationRequirement::None);
    assert_eq!(entry.idempotency, IdempotencyBehaviour::IdempotentRead);
    assert_eq!(entry.capability, CapabilityRequirement::None);
    assert_eq!(
        decide("session.images", entry.version, ActorIngress::LocalIpc),
        AuthorityDecision::Denied(DenialReason::ForbiddenIngress {
            ingress: ActorIngress::LocalIpc
        }),
        "the local socket is refused whatever it holds"
    );
}

/// The search path of the person's own terminal is reported at the host's local socket alone, under
/// `host.manage`: a paired device, a workflow, a plugin and a service client are refused by the
/// table, so no route of theirs has to narrow it.
#[test]
fn the_search_path_is_reported_at_the_local_socket_alone() {
    let name = "host.search_path.report";
    let entry = lookup(name).expect("host.search_path.report is in the registry");
    assert_eq!(entry.effect, EffectClass::Write);
    assert_eq!(entry.group, MethodGroup::HostAndEnvironment);
    assert_eq!(entry.ingress, &[ActorIngress::LocalIpc]);
    assert_eq!(
        entry.required_rights,
        &[RequiredRight::right(ActionRight::HostManage)]
    );
    assert_eq!(entry.confirmation, ConfirmationRequirement::None);
    for ingress in [
        ActorIngress::PairedDevice,
        ActorIngress::UnpairedPeer,
        ActorIngress::Workflow,
        ActorIngress::Plugin,
        ActorIngress::ServiceClient,
    ] {
        assert_eq!(
            decide(name, MethodVersion::V1, ingress),
            AuthorityDecision::Denied(DenialReason::ForbiddenIngress { ingress }),
            "{ingress:?} cannot report a search path"
        );
    }
}

/// What a host found of agent programs is read under `host.manage`, by the local owner and by a
/// paired device that may manage the host, and by nobody else.
#[test]
fn the_agent_programs_are_read_under_host_manage_and_by_nobody_else() {
    let name = "host.agent_programs.list";
    let entry = lookup(name).expect("host.agent_programs.list is in the registry");
    assert_eq!(entry.effect, EffectClass::Read);
    assert_eq!(entry.group, MethodGroup::HostAndEnvironment);
    assert_eq!(
        entry.ingress,
        &[ActorIngress::LocalIpc, ActorIngress::PairedDevice]
    );
    assert_eq!(
        entry.required_rights,
        &[RequiredRight::right(ActionRight::HostManage)],
        "it asks for host.manage and for nothing else"
    );
    assert_eq!(entry.history_filter, HistoryFilter::NotApplicable);
    assert_eq!(entry.freshness, FreshnessRequirement::CurrentAuthority);
    assert_eq!(entry.confirmation, ConfirmationRequirement::None);
    assert_eq!(entry.idempotency, IdempotencyBehaviour::IdempotentRead);
    assert_eq!(entry.capability, CapabilityRequirement::None);
    for ingress in [
        ActorIngress::UnpairedPeer,
        ActorIngress::Workflow,
        ActorIngress::Plugin,
        ActorIngress::ServiceClient,
    ] {
        assert_eq!(
            decide(name, MethodVersion::V1, ingress),
            AuthorityDecision::Denied(DenialReason::ForbiddenIngress { ingress }),
            "{ingress:?} cannot read what was found"
        );
    }
}

#[test]
fn setup_only_accepts_a_confirmed_paired_manager_action() {
    let entry = Method::PluginSetup.entry();
    assert_eq!(entry.effect, EffectClass::Write);
    assert_eq!(entry.ingress, &[ActorIngress::PairedDevice]);
    assert_eq!(
        entry.required_rights,
        &[RequiredRight::right(ActionRight::HostManage)]
    );
    assert_eq!(entry.freshness, FreshnessRequirement::ActionWindow);
    assert_eq!(entry.confirmation, ConfirmationRequirement::Always);
    assert_eq!(entry.idempotency, Method::PluginInstall.entry().idempotency);
    assert_eq!(entry.capability, Method::PluginInstall.entry().capability);
}
