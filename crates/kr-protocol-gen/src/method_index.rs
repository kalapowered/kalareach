//! The documentation's side of the method registry.
//!
//! A reader who meets a method on the wire has to be able to find it in `docs/`. Two things here
//! make sure of that. The method index is generated from the registry, so it lists every method in
//! the registry's groups and order and cannot list one the registry does not have. The check reads
//! the registry and every Markdown document under the documentation root other than the index,
//! which names every method by construction. It names each method that no other document mentions,
//! each index link whose document or section is not there any more, and each index link whose
//! section does not name the method it is linked from.
//!
//! What a link points at is decided here, in [`described_in`], one arm per method. The match is
//! exhaustive, so a method added to the registry does not build until somebody has decided which
//! section describes it.
//!
//! A link goes to the document and names the section in its words. The check reads lines, not
//! Markdown: a section is there when the document has a line that is one to six `#`, a space and
//! exactly the section's heading, outside a fenced block. It runs from that line to the next
//! heading of the same or a higher level, so its heading and its subsections are part of it.
//! Nothing here depends on how a page renders or anchors a heading.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kr_protocol::method::{Method, MethodGroup, REGISTRY};

/// Where the index is written, relative to the documentation root.
pub(crate) const INDEX_PATH: &str = "protocol/methods.md";

/// A hand-written document under the documentation root.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Document {
    /// Its path relative to the documentation root.
    pub(crate) path: &'static str,
    /// What the index calls it.
    pub(crate) label: &'static str,
}

/// One section of a hand-written document, named by its heading.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Section {
    /// The document it is in.
    pub(crate) document: Document,
    /// The heading's text, exactly as the document writes it.
    pub(crate) heading: &'static str,
}

const PROTOCOL: Document = Document {
    path: "protocol/README.md",
    label: "Protocol",
};
const HOST: Document = Document {
    path: "host/README.md",
    label: "Host",
};
const DESCRIBE: Document = Document {
    path: "describe/README.md",
    label: "Descriptions",
};
const PLATFORMS: Document = Document {
    path: "host/platforms.md",
    label: "Platforms",
};
const PAIRING: Document = Document {
    path: "pairing/README.md",
    label: "Pairing",
};
const DELIVERY: Document = Document {
    path: "delivery/README.md",
    label: "Delivery",
};
const CATALOGUE: Document = Document {
    path: "plugins/catalogue.md",
    label: "Plugin catalogue",
};
const PLUGIN_APPROVALS: Document = Document {
    path: "plugins/sdk.md",
    label: "Plugin approvals",
};
const CONTACT: Document = Document {
    path: "contact/README.md",
    label: "Agent contact",
};
const TRANSFER: Document = Document {
    path: "transfer/README.md",
    label: "Transfer",
};
const PROJECT: Document = Document {
    path: "project/README.md",
    label: "Project",
};
const VOICE: Document = Document {
    path: "voice/README.md",
    label: "Voice",
};
const AUTOMATION: Document = Document {
    path: "automation/README.md",
    label: "Automation",
};
const HOST_UPDATES: Document = Document {
    path: "host/updates.md",
    label: "Host updates",
};

const METHOD_REFERENCE: Document = Document {
    path: "protocol/method-reference.md",
    label: "Method reference",
};

const fn at(document: Document, heading: &'static str) -> Section {
    Section { document, heading }
}

/// The section that describes what a method does.
///
/// A guide of the part of the product a method belongs to describes it where that guide has a
/// section that does. The method reference describes the rest.
pub(crate) const fn described_in(method: Method) -> Section {
    match method {
        Method::HostInfo | Method::EnvironmentList | Method::HostDoctor => {
            at(METHOD_REFERENCE, "Host and environment reads")
        }
        Method::EnvironmentEnrol | Method::EnvironmentInventory | Method::EnvironmentRefresh => {
            at(HOST, "The enrolled environments, and the cached inventory")
        }
        Method::EnvironmentForget => at(METHOD_REFERENCE, "Forgetting an environment"),
        Method::EnvironmentCapabilities | Method::EnvironmentCapabilitiesCheck => {
            at(PLATFORMS, "What may be done on a desktop")
        }
        Method::DeliveryDestinationConfigure
        | Method::DeliveryDestinationRemove
        | Method::DeliveryDestinationList => at(DELIVERY, "Configuring and removing a destination"),
        Method::DeliveryDestinationSecretSet => at(DELIVERY, "Credentials"),
        Method::NetworkProxyLoginSet | Method::NetworkProxyLoginClear => {
            at(HOST, "The proxy login")
        }
        Method::PrivacySet | Method::PrivacyStatus | Method::PrivacyRetainedDelete => {
            at(HOST, "Privacy mode")
        }
        Method::BackupRead | Method::BackupBundleWrite => {
            at(HOST, "Reading a backup for a restore")
        }
        Method::BackupStatus | Method::BackupEnable => at(HOST, "Setting up backups"),
        Method::BackupCheckpoint => at(METHOD_REFERENCE, "The host's backup checkpoint"),
        Method::AccountSignIn
        | Method::AccountSignOut
        | Method::AccountStatus
        | Method::AccountStorageSignIn
        | Method::AccountStorageSignOut
        | Method::AccountStorageStatus => at(HOST, "Account sign-in"),
        Method::HostUpdateHandover => at(HOST_UPDATES, "The handover"),
        Method::HostStop => at(HOST_UPDATES, "Stopping the daemon on its local socket"),
        Method::HostSearchPathReport | Method::HostAgentProgramsList => {
            at(METHOD_REFERENCE, "Finding agent programs")
        }
        Method::OrganisationEnrol
        | Method::OrganisationList
        | Method::OrganisationPolicyApply
        | Method::OrganisationExclusiveSet
        | Method::OrganisationWithdraw
        | Method::MembershipPresent => at(HOST, "Organisation policy"),
        Method::DescriptionSetup | Method::DescriptionConfigure | Method::DescriptionDownload => {
            at(DESCRIBE, "Setup")
        }
        Method::HostPolicyConfirm => at(HOST, "The remote authority feed"),
        Method::MachineJoin | Method::MachineMerge | Method::MachineSplit => {
            at(HOST, "Machine groups")
        }

        Method::PairInvite | Method::PairFinish | Method::PairConfirm => {
            at(PAIRING, "The exchange")
        }
        Method::PairRedeem | Method::PairCancel | Method::PairStatus => at(PAIRING, "Direct QR"),

        Method::DeviceList => at(HOST, "Grants, sharing and revocation"),
        Method::DeviceRevoke => at(HOST, "Revocation"),
        Method::DeviceKeysComplete => at(METHOD_REFERENCE, "Completing a device's keys"),
        Method::DevicePreviewKeyUpdate => at(DELIVERY, "What travels, and what does not"),
        Method::DevicePushRegister => at(DELIVERY, "A paired device becomes a destination"),

        Method::CatalogueList | Method::PluginList | Method::PluginRemove => {
            at(HOST, "The plugin catalogue")
        }
        Method::CataloguePin | Method::PluginPin => {
            at(METHOD_REFERENCE, "Pinning a repository or a package")
        }
        Method::CatalogueAdd | Method::CatalogueRemove => at(CATALOGUE, "Enrolment comes first"),
        Method::CatalogueSync => at(CATALOGUE, "What a sync does"),

        Method::PluginInstall | Method::PluginSetup => {
            at(CATALOGUE, "Two activations, each atomic on its own")
        }
        Method::PluginEnable | Method::PluginDisable => {
            at(CATALOGUE, "Matching, enabling and binding")
        }
        Method::PluginGrant | Method::PluginCapabilities => {
            at(CATALOGUE, "Capabilities and qualification")
        }

        Method::PluginActionInvoke => at(PLUGIN_APPROVALS, "The call names the request"),

        Method::QuestionCreate => at(CONTACT, "What binds a helper to a session"),
        Method::QuestionReadOwn => at(CONTACT, "The caller token"),
        Method::QuestionCancelOwn | Method::QuestionCancel => at(CONTACT, "Cancellation"),
        Method::AlertCreate => at(METHOD_REFERENCE, "Alerts"),
        Method::AgentSignalSet => at(METHOD_REFERENCE, "Agent signals"),
        Method::ItemCreate => at(METHOD_REFERENCE, "Quiet items"),
        Method::QuestionRead => at(CONTACT, "Answering from the terminal"),
        Method::QuestionAnswer => at(CONTACT, "Questions"),

        Method::AgentToolsInstall
        | Method::AgentToolsInstallUser
        | Method::AgentToolsStatus
        | Method::AgentToolsRemove => at(CONTACT, "Installing the skill"),

        Method::SessionList
        | Method::SessionRead
        | Method::SessionGlance
        | Method::SessionProcesses
        | Method::SessionCommandResult => at(METHOD_REFERENCE, "Reading sessions"),
        Method::SessionCreate => at(HOST, "Creating a session"),
        Method::SessionClose => at(HOST, "Closure"),
        Method::SessionExternalStart => at(METHOD_REFERENCE, "Starting an external resource"),
        Method::SessionDescribe | Method::SessionRename => {
            at(HOST, "Session names and descriptions")
        }
        Method::SessionOpen => at(HOST, "Grants, sharing and revocation"),
        Method::SessionScreenPreview => at(HOST, "Grants, sharing and revocation"),

        Method::SessionAttach => at(METHOD_REFERENCE, "Attachments"),
        Method::SessionDetach | Method::AttachmentConfigure => at(METHOD_REFERENCE, "Attachments"),
        Method::AttachmentViewport | Method::TerminalResize | Method::TerminalGeometryTransfer => {
            at(HOST, "Who owns the size")
        }
        Method::TerminalPaletteSet => at(METHOD_REFERENCE, "The terminal palette"),

        Method::InputAcquire | Method::InputRelease | Method::InputWrite => {
            at(HOST, "Who may type")
        }
        Method::InputInterrupt => at(METHOD_REFERENCE, "Interrupting the foreground"),
        Method::InputPastePath | Method::InputPasteRead => {
            at(METHOD_REFERENCE, "Pasting a file's path")
        }

        Method::RootEditorEnter
        | Method::RootEditorLeave
        | Method::RootEditorFence
        | Method::RootEofDetach
        | Method::RootCommandAccepted
        | Method::ShellLaunch
        | Method::ShellLaunchSurface => at(PROTOCOL, "The root integration"),

        Method::ShellLaunchCommandsList
        | Method::ShellLaunchCommandsSave
        | Method::ShellLaunchCommandsRemove => at(PROTOCOL, "Saved launch commands"),

        Method::AgentCapabilities
        | Method::AgentSnapshot
        | Method::AgentCommands
        | Method::AgentTerminalCommands
        | Method::AgentPromptSubmit
        | Method::AgentPromptQueue
        | Method::AgentTurnSteer
        | Method::AgentTurnCancel
        | Method::AgentApprovalRespond
        | Method::AgentApprovalInspect => at(METHOD_REFERENCE, "The agent methods"),

        Method::DraftCreate
        | Method::DraftRead
        | Method::DraftUpdate
        | Method::DraftDiscard
        | Method::AgentDraftAddAttachment => at(TRANSFER, "Attachments, drafts and insertion"),
        Method::UploadBegin
        | Method::UploadStatus
        | Method::UploadChunk
        | Method::UploadFinish
        | Method::UploadCancel
        | Method::DownloadBegin
        | Method::DownloadChunk => at(TRANSFER, "The seven methods"),
        Method::TransferStreams => at(TRANSFER, "Asking a host which streams it takes"),
        Method::OfferBegin | Method::OfferAcknowledge => at(TRANSFER, "Offering a file to a phone"),
        Method::SessionImages => at(TRANSFER, "Listing a session's images"),

        Method::ProjectList
        | Method::ProjectRead
        | Method::ProjectInit
        | Method::ProjectClone
        | Method::ProjectAdopt
        | Method::ProjectOperationCancel
        | Method::WorkspaceList
        | Method::WorkspaceCreate
        | Method::WorkspaceRead
        | Method::WorkspaceRemove => at(PROJECT, "The ten methods"),
        Method::ProjectLocationList
        | Method::ProjectLocationAuthorise
        | Method::ProjectLocationWithdraw
        | Method::ProjectLocationAttach => at(PROJECT, "Authorised locations"),

        Method::DiffRead
        | Method::DiffApply
        | Method::DiffRevert
        | Method::ChangesetCapture
        | Method::ChangesetRead
        | Method::ChangesetTestReports
        | Method::ChangesetMaterialize => at(PROJECT, "Change sets"),

        Method::ReviewRead => at(METHOD_REFERENCE, "Reading review state"),
        Method::ReviewAcknowledge => at(HOST, "Review, and what it does not do"),
        Method::AttentionRead => at(HOST, "What a caller is served"),
        Method::AttentionAcknowledge => at(HOST, "Acknowledgement"),
        Method::AttentionQuietHours | Method::VisitAcknowledge => {
            at(METHOD_REFERENCE, "Quiet hours and visits")
        }
        Method::VisitChanged => at(HOST, "Changed since a visit"),

        Method::ActionCancel | Method::ActionRead => {
            at(METHOD_REFERENCE, "Reading and cancelling an action")
        }

        Method::OwnerConfirmationRequest
        | Method::OwnerConfirmationPending
        | Method::OwnerConfirmationComplete
        | Method::OwnerSignerEnrol
        | Method::OwnerSignerList
        | Method::OwnerSignerRemove => at(PAIRING, "Owner confirmation"),
        Method::HostClockEstablish => at(HOST, "The host time contract"),

        Method::EventsSubscribe
        | Method::EventsSnapshot
        | Method::AgentInstances
        | Method::AgentConversation
        | Method::HistoryPage => at(METHOD_REFERENCE, "Events, snapshots and history"),
        Method::HistoryTimes => at(HOST, "When output was produced"),

        Method::GrantCreate => at(HOST, "Grants, sharing and revocation"),
        Method::GrantRedeem | Method::GrantTransfer | Method::GrantHeld => at(PAIRING, "Grants"),
        Method::GrantRevoke => at(HOST, "Revocation"),
        Method::GrantList => at(HOST, "Grants, sharing and revocation"),

        Method::PushInstallationRegister
        | Method::PushSenderIssue
        | Method::PushSenderRenew
        | Method::PushSenderRevoke => at(PROTOCOL, "Push objects"),
        Method::MailboxRead | Method::MailboxDeliver | Method::MailboxAcknowledge => {
            at(METHOD_REFERENCE, "The mailbox")
        }
        Method::AuthoritySync => at(METHOD_REFERENCE, "The authority feed"),
        Method::SyncCompareExchange => at(METHOD_REFERENCE, "Settings sync"),
        Method::BackupManifest => at(METHOD_REFERENCE, "The backup manifest"),
        Method::StorageStatus
        | Method::StorageRetentionSet
        | Method::StorageUploadCreate
        | Method::StorageUploadPart
        | Method::StorageUploadComplete
        | Method::StorageUploadAbort
        | Method::StorageObjectRead
        | Method::StorageObjectDelete => at(METHOD_REFERENCE, "Managed storage"),

        Method::VoicePrepare | Method::VoiceStart => at(VOICE, "The rate a call runs under"),
        Method::VoiceStop => at(VOICE, "A voice session is not a terminal session"),
        Method::VoiceGrant => at(VOICE, "The voice grant"),
        Method::VoiceDelegate => at(VOICE, "What a delegation carries, and who reads it"),
        Method::VoiceContext => at(VOICE, "What the coordinator may read"),
        Method::VoiceControl | Method::VoiceContextSend => {
            at(VOICE, "A call on the host's own key")
        }
        Method::VoiceCredentialSet
        | Method::VoiceCredentialRemove
        | Method::VoiceCredentialForgetCalls => at(VOICE, "Where it goes"),

        Method::WorkflowInstall
        | Method::WorkflowEnable
        | Method::WorkflowPause
        | Method::WorkflowRun
        | Method::WorkflowRearm
        | Method::WorkflowRead => at(AUTOMATION, "The six methods"),
    }
}

/// Returns a link from the index to a section: to its document, naming the section.
fn link(section: &Section) -> String {
    let target = match section.document.path.strip_prefix("protocol/") {
        Some(sibling) => sibling.to_owned(),
        None => format!("../{}", section.document.path),
    };
    format!(
        "[{}: {}]({target})",
        section.document.label, section.heading
    )
}

/// Reads a line as a run of at least three backticks or tildes after at most three spaces, and
/// returns the delimiter, the length of the run and what follows it. A line indented further is
/// code, not a fence.
fn fence(line: &str) -> Option<(u8, usize, &str)> {
    let indent = line.bytes().take_while(|byte| *byte == b' ').count();
    if indent > 3 {
        return None;
    }
    let mark = *line.as_bytes().get(indent)?;
    if mark != b'`' && mark != b'~' {
        return None;
    }
    let length = line.as_bytes()[indent..]
        .iter()
        .take_while(|byte| **byte == mark)
        .count();
    (length >= 3).then(|| (mark, length, &line[indent + length..]))
}

/// Reads a line as an ATX heading and returns its level and its text: up to three spaces, one to
/// six `#`, then a space or a tab, or the end of the line. The text is what follows that one
/// character, as written.
fn atx(line: &str) -> Option<(usize, &str)> {
    let indent = line.bytes().take_while(|byte| *byte == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let level = rest.bytes().take_while(|byte| *byte == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    match rest[level..].chars().next() {
        None => Some((level, "")),
        Some(' ' | '\t') => Some((level, &rest[level + 1..])),
        Some(_) => None,
    }
}

/// Reads a line as a Setext underline and returns the level it gives the paragraph above it: up to
/// three spaces, then only `=` for level one or only `-` for level two, then any spaces and tabs.
fn setext_underline(line: &str) -> Option<usize> {
    let indent = line.bytes().take_while(|byte| *byte == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = line[indent..].trim_end_matches([' ', '\t']);
    let mark = *rest.as_bytes().first()?;
    if !rest.bytes().all(|byte| byte == mark) {
        return None;
    }
    match mark {
        b'=' => Some(1),
        b'-' => Some(2),
        _ => None,
    }
}

/// Returns true when a line can be a line of a paragraph that a Setext underline then turns into a
/// heading: it has text, is indented at most three spaces, and is not a rule, a list item, a quote,
/// a table row or markup.
fn paragraph_line(line: &str) -> bool {
    let indent = line.bytes().take_while(|byte| *byte == b' ').count();
    if indent > 3 {
        return false;
    }
    let rest = line[indent..].trim_end();
    if rest.is_empty() || rest.starts_with(['>', '|', '<']) {
        return false;
    }
    let marks = rest
        .bytes()
        .filter(|byte| matches!(byte, b'-' | b'*' | b'_'))
        .count();
    let a_rule = marks >= 3
        && rest
            .bytes()
            .all(|byte| matches!(byte, b'-' | b'*' | b'_' | b' ' | b'\t'));
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let a_list_item = match rest.as_bytes().get(digits) {
        Some(b'-' | b'*' | b'+') if digits == 0 => true,
        Some(b'.' | b')') => (1..=9).contains(&digits),
        _ => false,
    } && rest[digits + 1..]
        .chars()
        .next()
        .is_none_or(|next| matches!(next, ' ' | '\t'));
    !(a_rule || a_list_item)
}

/// Returns the heading lines of a document as (line number, level, text), in order.
///
/// A heading is an ATX heading (see [`atx`]) or a Setext heading: the lines of a paragraph above a
/// Setext underline, the line number being that of the paragraph's first line and the text its lines
/// joined by a space. A line inside a fenced block is no heading, and nor is a line inside an HTML
/// comment: a shell comment in a fence starts with `#` and ends no section. A block opens at a fence
/// whose text after the run holds no backtick when the run is of backticks, and ends at a fence of
/// the delimiter that opened it, at least as long as the opening and with nothing after the run, so
/// a fence of the other kind, a shorter one, or one with text after it, inside a block, is text. A
/// comment opens at `<!--` and ends at the first line that holds `-->`; the line that opens it is
/// read as any other line.
fn headings(lines: &[&str]) -> Vec<(usize, usize, String)> {
    let mut found = Vec::new();
    let mut open: Option<(u8, usize)> = None;
    let mut comment = false;
    let mut paragraph: Vec<(usize, &str)> = Vec::new();
    for (number, line) in lines.iter().enumerate() {
        if let Some((mark, length)) = open {
            if fence(line).is_some_and(|(closing, run, rest)| {
                closing == mark && run >= length && rest.trim_matches([' ', '\t']).is_empty()
            }) {
                open = None;
            }
            continue;
        }
        if comment {
            comment = !line.contains("-->");
            continue;
        }
        if let Some((mark, length, rest)) = fence(line)
            && (mark == b'~' || !rest.contains('`'))
        {
            open = Some((mark, length));
            paragraph.clear();
            continue;
        }
        if let Some((level, text)) = atx(line) {
            found.push((number, level, text.to_owned()));
            paragraph.clear();
        } else if let (Some(level), Some((start, _))) = (setext_underline(line), paragraph.first())
        {
            let text: Vec<&str> = paragraph.iter().map(|(_, text)| text.trim()).collect();
            found.push((*start, level, text.join(" ")));
            paragraph.clear();
        } else if paragraph_line(line) {
            paragraph.push((number, line));
        } else {
            paragraph.clear();
        }
        comment = line
            .find("<!--")
            .is_some_and(|start| !line[start + 4..].contains("-->"));
    }
    found
}

/// Returns true when a document has a heading line with exactly this text.
pub(crate) fn has_heading(text: &str, heading: &str) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    headings(&lines)
        .iter()
        .any(|(_, _, found)| found == heading)
}

/// Returns the text of each section of a document that has exactly this heading, from the heading
/// line to the next heading of the same or a higher level.
fn sections(text: &str, heading: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let marks = headings(&lines);
    marks
        .iter()
        .enumerate()
        .filter(|(_, (_, _, found))| found == heading)
        .map(|(position, (start, level, _))| {
            let end = marks[position + 1..]
                .iter()
                .find(|(_, later, _)| later <= level)
                .map_or(lines.len(), |(number, _, _)| *number);
            lines[*start..end].join("\n")
        })
        .collect()
}

/// Returns a group's title, from its wire name.
fn group_title(group: MethodGroup) -> String {
    let value = serde_json::to_value(group).expect("a method group serialises");
    let name = value.as_str().expect("a method group is a string");
    let mut title = name.replace('_', " ");
    title[..1].make_ascii_uppercase();
    title
}

/// Returns a registry value's wire name.
fn wire_name(value: impl serde::Serialize) -> String {
    let value = serde_json::to_value(value).expect("a registry value serialises");
    value
        .as_str()
        .expect("a registry value is a string")
        .to_owned()
}

/// The index's opening, one line of Markdown each.
const HEADER: &[&str] = &[
    "# Method index",
    "",
    "<!-- Generated by kr-protocol-gen from crates/kr-protocol/src/method.rs. Do not edit by hand. -->",
    "",
    "Every method in the method registry, in the registry's groups and in its order. Anything not",
    "listed is denied.",
    "",
    "Each row gives the method's effect, the ingress classes that may reach it and the registry's own",
    "summary. The complete authority entry of every method is in",
    "[`packages/protocol/schema/method-authority.json`](../../packages/protocol/schema/method-authority.json),",
    "and [the method and authority table](README.md#the-method-and-authority-table) explains its fields.",
    "The last column names the section that describes what the method does and links to its",
    "document.",
    "",
    "> The controller forwards `session.glance`, but the current worker provides no live state. Callers receive `not_available` with both times set to `null`. The controller omits sessions outside the caller's grant or without a known worker.",
];

/// Returns the method index.
pub(crate) fn render() -> String {
    let mut out = HEADER.join("\n");
    out.push('\n');
    let mut group = None;
    for entry in REGISTRY {
        if group != Some(entry.group) {
            group = Some(entry.group);
            out.push_str(&format!(
                "\n## {}\n\n| Method | Effect | Ingress | Summary | Described in |\n\
                 | --- | --- | --- | --- | --- |\n",
                group_title(entry.group)
            ));
        }
        let ingress: Vec<String> = entry
            .ingress
            .iter()
            .map(|ingress| format!("`{}`", ingress.as_str()))
            .collect();
        let described = link(&described_in(entry.method));
        out.push_str(&format!(
            "| `{}` | {} | {} | {} | {} |\n",
            entry.name,
            wire_name(entry.effect),
            ingress.join(", "),
            entry.summary.replace('|', "\\|"),
            described
        ));
    }
    out
}

/// Returns a description of every index link whose document or section is not there, and of every
/// one whose section does not name the method that links to it.
pub(crate) fn broken_links(docs: &Path) -> Vec<String> {
    let mut documents: BTreeMap<&str, Option<String>> = BTreeMap::new();
    let mut broken = Vec::new();
    for entry in REGISTRY {
        let section = described_in(entry.method);
        let path = section.document.path;
        let text = documents
            .entry(path)
            .or_insert_with(|| std::fs::read_to_string(docs.join(path)).ok());
        match text {
            None => broken.push(format!(
                "{}: {path} is not a document under {}",
                entry.name,
                docs.display()
            )),
            Some(text) if !has_heading(text, section.heading) => broken.push(format!(
                "{}: {path} has no heading line \"{}\"",
                entry.name, section.heading
            )),
            Some(text)
                if !sections(text, section.heading)
                    .iter()
                    .any(|body| names(body, entry.name)) =>
            {
                broken.push(format!(
                    "{}: the section \"{}\" of {path} does not name it",
                    entry.name, section.heading
                ));
            }
            Some(_) => {}
        }
    }
    broken
}

/// Returns every Markdown document under `root`, in path order.
///
/// Symbolic links are not followed: a document is a file in the tree.
pub(crate) fn markdown_documents(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() && path.extension().is_some_and(|extension| extension == "md")
            {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Returns true when `text` names `name` as a whole method name.
///
/// `session.read` inside `session.read_own`, or `pair.status` inside a longer dotted name, is not
/// a mention of it. A full stop that ends a sentence is.
pub(crate) fn names(text: &str, name: &str) -> bool {
    let bytes = text.as_bytes();
    let continues = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    text.match_indices(name).any(|(start, _)| {
        let end = start + name.len();
        let opens = start == 0 || !(continues(bytes[start - 1]) || bytes[start - 1] == b'.');
        let closes = match bytes.get(end) {
            None => true,
            Some(&b'.') => !bytes.get(end + 1).copied().is_some_and(continues),
            Some(&byte) => !continues(byte),
        };
        opens && closes
    })
}

/// Returns the registry methods that no Markdown document under `docs` names, in registry order.
///
/// The index is not one of the documents: it lists every method, so counting it would leave
/// nothing to find.
pub(crate) fn unnamed_methods(docs: &Path) -> std::io::Result<Vec<&'static str>> {
    let mut texts = Vec::new();
    for document in markdown_documents(docs)? {
        if document
            .strip_prefix(docs)
            .is_ok_and(|relative| relative == Path::new(INDEX_PATH))
        {
            continue;
        }
        texts.push(std::fs::read_to_string(&document)?);
    }
    Ok(REGISTRY
        .iter()
        .map(|entry| entry.name)
        .filter(|name| !texts.iter().any(|text| names(text, name)))
        .collect())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use kr_protocol::method::REGISTRY;

    use super::{
        INDEX_PATH, broken_links, described_in, has_heading, headings, markdown_documents, names,
        render, sections, unnamed_methods,
    };

    fn docs() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs")
    }

    /// A copy of the documentation in a directory of the test's own, removed when it is dropped.
    struct DocsCopy(PathBuf);

    impl DocsCopy {
        fn of_the_documentation(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("kr-protocol-gen-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let source = docs();
            for document in markdown_documents(&source).expect("read the documentation") {
                let relative = document.strip_prefix(&source).expect("under the root");
                let target = root.join(relative);
                std::fs::create_dir_all(target.parent().expect("a parent")).expect("create");
                std::fs::copy(&document, &target).expect("copy");
            }
            Self(root)
        }

        fn edit(&self, document: &str, from: &str, to: &str) {
            let path = self.0.join(document);
            let text = std::fs::read_to_string(&path).expect("read");
            assert!(text.contains(from), "{document} holds {from:?}");
            std::fs::write(&path, text.replacen(from, to, 1)).expect("write");
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for DocsCopy {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_name_is_found_only_as_a_whole_method_name() {
        assert!(names("call `session.read` first", "session.read"));
        assert!(names("session.read", "session.read"));
        assert!(names("it answers session.read.", "session.read"));
        assert!(!names("`session.read_own`", "session.read"));
        assert!(!names("`xsession.read`", "session.read"));
        assert!(!names("`plugin.session.read`", "session.read"));
        assert!(!names("`session.read.page`", "session.read"));
    }

    #[test]
    fn the_committed_index_is_what_the_registry_generates() {
        let path = docs().join(INDEX_PATH);
        let committed = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        assert!(
            committed == render(),
            "{} is out of date; run `cargo run -p kr-protocol-gen`",
            path.display()
        );
    }

    /// KR-REQ-01.24: a reader who follows a method's link in the index finds the method in the
    /// section it lands on, by its wire name, and not only a section of that title.
    #[test]
    fn every_index_link_lands_on_a_section_that_names_its_method() {
        assert_eq!(broken_links(&docs()), Vec::<String>::new());
    }

    #[test]
    fn every_registry_method_is_named_in_a_document() {
        assert_eq!(
            unnamed_methods(&docs()).expect("read the documentation"),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn a_link_whose_heading_changed_is_broken() {
        let copy = DocsCopy::of_the_documentation("renamed-heading");
        copy.edit(
            "plugins/catalogue.md",
            "## What a sync does\n",
            "## What synchronising does\n",
        );
        assert_eq!(
            broken_links(copy.path()),
            ["catalogue.sync: plugins/catalogue.md has no heading line \"What a sync does\""]
        );
    }

    /// KR-REQ-01.24: a section that does not name a method is a broken link for that method alone:
    /// the method named in another section of the same document does not mend it, and a name in
    /// the section's subsection is a name in the section.
    #[test]
    fn a_link_to_a_section_that_does_not_name_its_method_is_broken() {
        let copy = DocsCopy::of_the_documentation("section-without-the-name");
        copy.edit(
            "plugins/catalogue.md",
            "## What a sync does\n",
            "## What a sync does\n\n### A part\n\n`catalogue.sync` runs here.\n\n## After the sync\n",
        );
        assert_eq!(broken_links(copy.path()), Vec::<String>::new());
        copy.edit(
            "plugins/catalogue.md",
            "`catalogue.sync` runs here.",
            "The sync runs here.",
        );
        assert_eq!(
            broken_links(copy.path()),
            [
                "catalogue.sync: the section \"What a sync does\" of plugins/catalogue.md does not name it"
            ]
        );
    }

    /// KR-REQ-01.24: a line in a fenced block is never a heading and never ends a section, whatever
    /// else the block holds: a fence of the other kind or a shorter fence is text inside it. A
    /// heading that names the method is part of its section.
    #[test]
    fn a_fenced_block_holds_no_heading_and_ends_no_section() {
        let document = "## Target\n\n```sh\n# a comment, not a heading\n```\n\n`one.method`\n\n\
                        ~~~~~text\n## Inside\n````markdown\n```\n````\n## Still inside\n~~~~~\n\n\
                        `two.method`\n\n## After\n\n## `three.method`\n";
        assert!(has_heading(document, "Target"));
        assert!(has_heading(document, "After"));
        assert!(!has_heading(document, "a comment, not a heading"));
        assert!(!has_heading(document, "Inside"));
        assert!(!has_heading(document, "Still inside"));
        let target = sections(document, "Target");
        assert_eq!(target.len(), 1);
        assert!(names(&target[0], "one.method") && names(&target[0], "two.method"));
        assert!(!names(&target[0], "three.method"));
        let named_by_its_heading = sections(document, "`three.method`");
        assert!(names(&named_by_its_heading[0], "three.method"));
    }

    /// KR-REQ-01.24: each rule that makes a fenced block end where a reader sees it end, one case
    /// for each, so that dropping any one changes a result. In every document `X` is the heading a
    /// reader does not see and `Y` the one it does; the fence rules decide which are found.
    #[test]
    fn a_fenced_block_opens_and_ends_by_its_own_rules() {
        let found = |document: &str| -> Vec<String> {
            let lines: Vec<&str> = document.lines().collect();
            headings(&lines)
                .into_iter()
                .map(|(_, _, text)| text)
                .collect()
        };
        let cases: [(&str, &str, &[&str]); 9] = [
            (
                "a shorter fence of the same kind does not end it",
                "~~~~~\n~~~\n## X\n~~~~~\n## Y\n",
                &["Y"],
            ),
            (
                "a longer fence of the other kind does not end it",
                "```\n~~~~~\n## X\n```\n## Y\n",
                &["Y"],
            ),
            (
                "a fence with text after it does not end it",
                "```\n``` text\n## X\n```\n## Y\n",
                &["Y"],
            ),
            (
                "a longer fence of its own kind ends it",
                "```\n## X\n`````\n## Y\n",
                &["Y"],
            ),
            (
                "a closing fence may be followed by spaces",
                "```\n## X\n```  \n## Y\n",
                &["Y"],
            ),
            (
                "backticks in a backtick fence's text make it no fence",
                "```lang`x\n## X\n## Y\n",
                &["X", "Y"],
            ),
            (
                "a fence indented four spaces is code, not a fence",
                "    ```\n## X\n## Y\n",
                &["X", "Y"],
            ),
            (
                "a closing fence indented four spaces ends nothing",
                "```\n## X\n    ```\n## X\n```\n## Y\n",
                &["Y"],
            ),
            (
                "an unclosed fence runs to the end of the document",
                "## Y\n```\n## X\n",
                &["Y"],
            ),
        ];
        for (rule, document, expected) in cases {
            assert_eq!(found(document), expected, "{rule}");
        }
        assert_eq!(
            found("~~~ info with `ticks`\n## X\n~~~\n## Y\n  ```sh\n## X\n  ```\n"),
            ["Y"],
            "a tilde fence takes any text, and a fence indented up to three spaces is one"
        );
    }

    /// KR-REQ-01.24: a heading is read as a reader reads it: an ATX heading indented up to three
    /// spaces or separated from its marker by a tab, and a Setext heading under a line of `=` or
    /// `-`; and the text of an HTML comment holds none. In each document `X` is what a reader does
    /// not see as a heading and `Y` what it does.
    #[test]
    fn a_heading_is_read_as_a_reader_reads_it() {
        let found = |document: &str| -> Vec<String> {
            let lines: Vec<&str> = document.lines().collect();
            headings(&lines)
                .into_iter()
                .map(|(_, _, text)| text)
                .collect()
        };
        let cases: [(&str, &str, &[&str]); 16] = [
            ("up to three spaces of indentation", "   ## Y\n", &["Y"]),
            ("four spaces are code", "    ## X\n## Y\n", &["Y"]),
            ("a tab between the marker and the text", "##\tY\n", &["Y"]),
            ("a heading with no text", "##\n## Y\n", &["", "Y"]),
            ("a Setext heading under equals signs", "Y\n===\n", &["Y"]),
            ("a Setext heading under dashes", "Y\n---\n", &["Y"]),
            (
                "a Setext underline indented three spaces, and spaces after the text and the line",
                "Y  \n   ===  \n",
                &["Y"],
            ),
            (
                "the lines of a paragraph are one Setext heading",
                "one\ntwo\n---\n",
                &["one two"],
            ),
            (
                "a rule after a blank line is no heading",
                "text\n\n---\n## Y\n",
                &["Y"],
            ),
            (
                "dashes under a list item are a rule",
                "- item\n---\n## Y\n",
                &["Y"],
            ),
            (
                "dashes under a table row are no heading",
                "| a | b |\n---\n## Y\n",
                &["Y"],
            ),
            (
                "a comment holds no heading",
                "<!--\n## X\n-->\n## Y\n",
                &["Y"],
            ),
            (
                "a comment on one line holds nothing after it",
                "<!-- ## X -->\n## Y\n",
                &["Y"],
            ),
            (
                "a fence in a comment opens no block",
                "<!--\n```\n-->\n## Y\n",
                &["Y"],
            ),
            (
                "a comment in a fenced block is text",
                "```\n<!--\n```\n## Y\n-->\n",
                &["Y"],
            ),
            (
                "a heading that ends in a comment is a heading, and the comment runs on",
                "## Y <!-- note\n## X\n-->\n",
                &["Y <!-- note"],
            ),
        ];
        let problems: Vec<String> = cases
            .into_iter()
            .filter(|(_, document, expected)| found(document) != *expected)
            .map(|(rule, document, expected)| {
                format!(
                    "{rule}: {document:?} read as {:?}, not {expected:?}",
                    found(document)
                )
            })
            .collect();
        assert_eq!(problems, Vec::<String>::new());
    }

    /// KR-REQ-01.24: a section runs to the next heading of its own level or a higher one, however
    /// that heading is written, and not to a line a reader does not see as a heading: a method named
    /// after a sibling heading is in the sibling, and one named after a `###` heading is in it.
    #[test]
    fn a_section_ends_at_the_next_heading_of_its_level_or_a_higher_one() {
        let named = |document: &str, heading: &str, method: &str| -> bool {
            let found = sections(document, heading);
            assert_eq!(found.len(), 1, "{document:?}");
            names(&found[0], method)
        };
        let after = "### Target\n\n`one.method`\n\n## Next\n\n`two.method`\n";
        assert!(named(after, "Target", "one.method"));
        assert!(
            !named(after, "Target", "two.method"),
            "a heading of a higher level ends the section"
        );
        let below = "## Target\n\n### Part\n\n`one.method`\n\n## Next\n\n`two.method`\n";
        assert!(named(below, "Target", "one.method"));
        assert!(!named(below, "Target", "two.method"));
        let confused: Vec<&str> = [
            ("an indented heading", " ## Elsewhere"),
            ("a tab-separated heading", "##\tElsewhere"),
            ("a Setext heading", "Elsewhere\n---"),
        ]
        .into_iter()
        .filter(|(_, sibling)| {
            named(
                &format!("## Target\n\n{sibling}\n`one.method`\n"),
                "Target",
                "one.method",
            )
        })
        .map(|(how, _)| how)
        .collect();
        assert_eq!(
            confused,
            Vec::<&str>::new(),
            "a method after these is in the sibling, not in the section above"
        );
        let hidden = "## Target\n\n<!--\n## Fake\n-->\n`one.method`\n";
        assert!(
            named(hidden, "Target", "one.method"),
            "a heading in a comment ends nothing"
        );
    }

    #[test]
    fn a_heading_line_is_one_to_six_hashes_a_space_and_exactly_the_text() {
        let text = "# Title\n## The exchange\n### Budgets\n### Spaced  \n####### Seven\n#Tight\n\
                    The exchange, again\n";
        assert!(has_heading(text, "Title"));
        assert!(has_heading(text, "The exchange"));
        assert!(has_heading(text, "Budgets"));
        assert!(!has_heading(text, "Spaced"));
        assert!(!has_heading(text, "Seven"));
        assert!(!has_heading(text, "Tight"));
        assert!(!has_heading(text, "The exchange, again"));
        assert!(!has_heading(text, "exchange"));
    }

    #[test]
    fn a_link_to_a_missing_document_is_broken() {
        let copy = DocsCopy::of_the_documentation("missing-document");
        std::fs::remove_file(copy.path().join("automation/README.md")).expect("remove");
        let broken = broken_links(copy.path());
        let described_there = REGISTRY
            .iter()
            .filter(|entry| described_in(entry.method).document.path == "automation/README.md")
            .count();
        assert!(
            described_there > 0,
            "the automation methods are described there"
        );
        assert_eq!(broken.len(), described_there, "{broken:?}");
        assert!(
            broken
                .iter()
                .all(|line| line.contains("automation/README.md is not a document")),
            "{broken:?}"
        );
    }

    #[test]
    fn the_index_does_not_count_as_a_document_that_names_a_method() {
        let root =
            std::env::temp_dir().join(format!("kr-protocol-gen-index-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let copy = DocsCopy(root);
        std::fs::create_dir_all(copy.path().join("protocol")).expect("create");
        std::fs::create_dir_all(copy.path().join("host")).expect("create");
        std::fs::write(copy.path().join(INDEX_PATH), render()).expect("write the index");
        std::fs::write(
            copy.path().join("host/README.md"),
            "`session.read` answers one session.\n",
        )
        .expect("write");
        let unnamed = unnamed_methods(copy.path()).expect("read the documentation");
        assert!(!unnamed.contains(&"session.read"), "{unnamed:?}");
        assert!(unnamed.contains(&"session.list"), "{unnamed:?}");
        assert_eq!(unnamed.len(), REGISTRY.len() - 1, "{unnamed:?}");
    }
}
