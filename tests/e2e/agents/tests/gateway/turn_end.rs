//! Part 14.35a: the end of an agent's turn, reported by the agent's own hook, is one review, one
//! inbox item and one change since the visit, read from a paired owner device.
//!
//! The agent is a copy of the shell placed as `claude` and typed under the claude-code package's
//! command integration, so the host launches it as it launches the vendor build: with its
//! registration, under the forwarder the host placed. The script it runs reports to the worker as
//! the vendor's hooks do, by piping a payload into `kr-hook claude-code hook`, and each forwarder is
//! the shell's own child (or, where a case says so, the child of a shell that stays beneath it).
//! What this shows is the host half: the forwarder, the registration, the worker's socket, the
//! journal, the daemon, the attention engine and the device's reads, all real. What it does not
//! show is the vendor's own `Stop`: that the package registers it, that the vendor fires it with
//! its own payload at the end of a real turn, and that the turn's identifier is the agent's own.
//!
//! One flow holds every claim, and the page of the whole session is read, so that a review of a
//! turn that was never to be reviewed is counted:
//!
//! 1. A `SessionStart` for the first thread selects it, and the script holds until the case has
//!    read the thread as selected.
//! 2. Two `Stop` reports for that selected thread, each failing one condition of the worker's
//!    rule: one from a forwarder beneath a shell that stays (not the agent's own child), one from
//!    a forwarder forked before the `SessionStart` (so not started after the binding began).
//! 3. A `SessionStart` for a second thread, then a `Stop` for it from a forwarder started a clock
//!    tick later. The review of the second thread is the positive claim, and the control of the
//!    page: the first thread's two reports were applied before it, so a review of the first thread
//!    would be on the page beside it.
//! 4. The owner acknowledges the version it read, and the script fires a second `Stop`.
//!
//! An absence counts only where the forwarder that carried it was started with the registration
//! set, ended with status 0 and wrote nothing to its standard error.

use super::*;

use kr_e2e_agents::build::quote;
use kr_e2e_agents::turn_end::{Page, acknowledged, first_turn, second_turn};
use kr_protocol::attention::{
    AttentionReadParams, AttentionReadResult, ReviewAcknowledgeParams, ReviewAcknowledgeResult,
    ReviewReadParams, ReviewReadResult, VisitChangedParams, VisitChangedResult,
};
use kr_protocol::scalars::U64;

/// The script's first words: the registration it ran under, and the helpers. `start` forks a
/// forwarder at once, as this shell's own child (or beneath a shell that stays and ends with the
/// forwarder's own status), and holds its input until `feed` gives it; `later` waits until the clock tick has passed `$1`, since the
/// worker compares the kernel's start ticks of the forwarders (where the system keeps none, there
/// is nothing to wait for).
pub(super) const PRELUDE: &str = r#"
hook=@HOOK@
t1=@T1@
t2=@T2@
exec 7>f
say() { printf '%s\n' "$*" >&7; }
say "registration=${KR_REGISTRATION:+set}"
payload() { printf '{"session_id":"%s","hook_event_name":"%s"%s}' "$1" "$2" "$3"; }
tick() { local s; read -r -a s < /proc/self/stat 2>/dev/null && printf '%s' "${s[21]}"; }
later() {
  local n=0
  [ -n "$1" ] || return 0
  until [ "$(tick)" -gt "$1" ]; do
    n=$((n + 1))
    [ "$n" -lt 100000 ] || { say "no-later-tick"; exit 3; }
  done
}
wait_for() {
  local n=0
  until [ -e "$1" ]; do
    n=$((n + 1))
    [ "$n" -lt 1200 ] || { say "no-$1"; exit 4; }
    sleep 0.1
  done
}
start() {
  mkfifo "$1.in"
  if [ "$2" = grand ]; then
    sh -c '"$0" claude-code hook; exit $?' "$hook" < "$1.in" 2> "$1.err" > /dev/null &
  else
    "$hook" claude-code hook < "$1.in" 2> "$1.err" > /dev/null &
  fi
  pid=$!
  tick=
  local s
  read -r -a s < "/proc/$pid/stat" 2>/dev/null && tick=${s[21]}
  eval "pid_$1=$pid; tick_$1=$tick"
}
feed() {
  local e=0 p t rc
  printf '%s' "$2" > "$1.in"
  eval "p=\$pid_$1; t=\$tick_$1"
  wait "$p"
  rc=$?
  [ -s "$1.err" ] && e=1
  say "$1 exit=$rc stderr=$e tick=$t"
}
"#;

/// A forwarder forked before the `SessionStart` that begins the binding, its input held.
const EARLY_START: &str = "start early direct\n";

/// The `SessionStart` of the first thread, and a hold until the case has read the thread as
/// selected: the two reports that follow are judged against a binding that is known to name it.
const FIRST: &str = r#"
start first direct
feed first "$(payload "$t1" SessionStart ',"source":"startup"')"
wait_for one
"#;

/// The two reports for the first thread that are not the agent's own turn's end.
const NEGATIVES: &str = r#"
later "$tick_first"
start grand grand
feed grand "$(payload "$t1" Stop '')"
feed early "$(payload "$t1" Stop '')"
"#;

/// The `SessionStart` of the second thread.
const SECOND: &str = r#"
start second direct
feed second "$(payload "$t2" SessionStart ',"source":"startup"')"
"#;

/// The turn's end for the second thread, a tick after its start, and a second end after the
/// owner acknowledged the first.
const POSITIVE: &str = r#"
later "$tick_second"
start stop direct
feed stop "$(payload "$t2" Stop '')"
wait_for go
start again direct
feed again "$(payload "$t2" Stop '')"
say done
"#;

/// The script of the agent: its parts, with the forwarder and the threads named.
fn script(hook: &Path, first: &str, second: &str) -> String {
    [PRELUDE, EARLY_START, FIRST, NEGATIVES, SECOND, POSITIVE]
        .concat()
        .replace("@HOOK@", &quote(&hook.display().to_string()))
        .replace("@T1@", &quote(first))
        .replace("@T2@", &quote(second))
}

/// What the script said, by line, from the pipe the case holds open.
fn said(reader: &mut FifoReader) -> Vec<String> {
    reader.poll();
    reader.lines()
}

/// Waits until a line of the script starts with `prefix`, and returns it.
pub(super) fn line_starting(reader: &mut FifoReader, prefix: &str, why: &str) -> String {
    let started = Instant::now();
    loop {
        let lines = said(reader);
        if let Some(line) = lines.iter().find(|line| line.starts_with(prefix)) {
            return line.clone();
        }
        assert!(
            started.elapsed() < LIVENESS,
            "{why}: the script said nothing that starts {prefix:?} within {LIVENESS:?}: {lines:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// What the owner's device reads of the session: its reviews, its inbox and its changes.
fn read_page(ctx: &Context, remote: &Remote, session_id: SessionId) -> Result<Page, String> {
    let reviews: ReviewReadResult = ctx
        .runtime
        .block_on(remote.read(
            Method::ReviewRead,
            &ReviewReadParams {
                session_id: Nullable::some(session_id),
                subject: Nullable::null(),
                max_reviews: U64::new(50),
                after: Nullable::null(),
            },
        ))
        .map_err(|why| format!("review.read: {why}"))?;
    let inbox: AttentionReadResult = ctx
        .runtime
        .block_on(remote.read(
            Method::AttentionRead,
            &AttentionReadParams {
                session_id: Nullable::some(session_id),
                include_acknowledged: true,
                max_items: U64::new(50),
                after: Nullable::null(),
            },
        ))
        .map_err(|why| format!("attention.read: {why}"))?;
    let changed: VisitChangedResult = ctx
        .runtime
        .block_on(remote.read(
            Method::VisitChanged,
            &VisitChangedParams {
                session_id,
                max_changes: U64::new(50),
                summarise: false,
            },
        ))
        .map_err(|why| format!("visit.changed: {why}"))?;
    if reviews.more || inbox.more || changed.more {
        return Err("a page of the session's reads is not the whole of it".to_owned());
    }
    Ok(Page::of(
        session_id,
        reviews.reviews,
        &inbox.items,
        &changed.changes,
    ))
}

/// Lets the script go on past the point where it waits for the file `name`, which is made in the
/// working directory the case holds.
pub(super) fn open_gate(ctx: &Context, name: &str) {
    ctx.work
        .as_ref()
        .expect("the working directory was recorded")
        .create_new(ctx.run.root(), ctx.run.pin(), name, b"go\n")
        .unwrap_or_else(|why| panic!("the {name} file: {why}"));
}

/// Reads the page until `holds`, within the liveness bound, and returns the last page read: the case
/// judges it and says what it held. The wait never fails on its own account, so that the case's own
/// assertion is the one that fails where the host showed nothing.
pub(super) fn page_within(
    ctx: &Context,
    remote: &Remote,
    session_id: SessionId,
    holds: impl Fn(&Page) -> bool,
) -> Page {
    let started = Instant::now();
    let mut last = None;
    loop {
        match read_page(ctx, remote, session_id) {
            Ok(page) if holds(&page) => return page,
            Ok(page) => last = Some(page),
            Err(why) if started.elapsed() >= LIVENESS => {
                panic!("the device's reads of the session failed: {why}")
            }
            Err(_) => {}
        }
        if started.elapsed() >= LIVENESS {
            return last.expect("a page read within the bound");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Part 14.35a on the stand-in arm.
///
/// KR-REQ-14.35, KR-REQ-18.01 and KR-REQ-25.04, the turn half: a turn that ends in an agent's
/// session, reported by the agent's own hook through the forwarder the host placed, is one review
/// at a version of its own, one inbox item and one change since the visit, and a report that is not
/// the agent's own or not later than its binding is none of them.
#[test]
fn gateway_a_turn_that_ends_in_a_typed_claude_code_is_one_review_one_item_and_one_change() {
    const TEST: &str =
        "gateway_a_turn_that_ends_in_a_typed_claude_code_is_one_review_one_item_and_one_change";
    run_case_in(
        Setup {
            claude_code: Some(claude_recipe::Program::Shell),
            no_login: true,
            ..Setup::default()
        },
        "staged-14-35a",
        "14.35a",
        TEST,
        "",
        |ctx, session| {
            let session_id = session.session_id();
            let remote = &session.remote;
            let first = kr_ipc::new_uuid().to_string();
            let second = kr_ipc::new_uuid().to_string();
            // The script and the pipe it reports in are made before the agent starts: nothing of
            // the run is written through a path after that.
            let directory = ctx.run.root().join("s");
            kr_ipc::paths::create_private_tree(ctx.run.root(), &directory)
                .expect("a directory for the script");
            let file = directory.join("turn-end.sh");
            std::fs::write(&file, script(&ctx.run.binary("kr-hook"), &first, &second))
                .expect("the agent's script");
            let pipe = Fifo::made_in(ctx, "f");
            let mut reader = pipe.reader(ctx);
            match session
                .person
                .reads_the_environment(&session.person.expected)
            {
                Ok(compared) => eprintln!("{compared}"),
                Err(why) => panic!("{why}"),
            }
            session.environment_read.set(true);
            if session.stand_in_leaves_the_tree {
                session.host.agent_is_a_stand_in();
            }
            session.host.agent_starts();
            session
                .person
                .types(&format!("claude {}", quote(&file.display().to_string())));
            let instance = ctx
                .instances_within(remote, session_id, "the instance", |read| {
                    !read.agent_instances.instances.is_empty()
                })
                .unwrap_or_else(|why| panic!("the typed agent is announced: {why}"))
                .agent_instances
                .instances[0]
                .application_instance_id;

            let registration = line_starting(&mut reader, "registration=", "the launch");
            assert_eq!(
                registration, "registration=set",
                "the launch ran the agent under the host's registration"
            );
            // The `SessionStart` reached the worker through a forwarder that was the agent's own
            // child and the host's installed one: the binding names the thread.
            let _first_selected = ctx
                .binding_within(
                    remote,
                    session_id,
                    instance,
                    "the first thread",
                    |binding| thread_of(binding).as_deref() == Some(first.as_str()),
                )
                .unwrap_or_else(|why| panic!("the hook's thread was not selected: {why}"));
            open_gate(ctx, "one");
            let page = page_within(ctx, remote, session_id, |page| {
                !page.reviews.is_empty() && !page.items.is_empty() && !page.changes.is_empty()
            });
            let first_read = first_turn(session_id, &second, &page);
            assert!(
                first_read.is_ok(),
                "one review for the turn the agent ended: {first_read:?}"
            );
            let seen = first_read.expect("judged above");
            let binding = ctx.binding(remote, session_id, instance);
            assert_eq!(
                thread_of(&binding).as_deref(),
                Some(second.as_str()),
                "the binding names the thread of the turn that ended"
            );
            let review = page.reviews[0].clone();

            // Every forwarder the script started was delivered: its registration was set, it ended
            // with status 0 and wrote nothing to its standard error.
            let stopped = line_starting(&mut reader, "stop ", "the turn's end");
            let lines = said(&mut reader);
            for name in ["early", "first", "grand", "second", "stop"] {
                let line = lines
                    .iter()
                    .find(|line| line.starts_with(&format!("{name} ")))
                    .unwrap_or_else(|| {
                        panic!("the script reported no {name} forwarder: {lines:?}")
                    });
                assert!(
                    line.contains(" exit=0 stderr=0 "),
                    "the {name} forwarder was not delivered cleanly: {line}"
                );
            }
            let ticks = |name: &str| -> Option<u64> {
                lines
                    .iter()
                    .find(|line| line.starts_with(&format!("{name} ")))
                    .and_then(|line| line.rsplit("tick=").next())
                    .and_then(|tick| tick.trim().parse().ok())
            };
            if let (Some(early), Some(started)) = (ticks("early"), ticks("first")) {
                assert!(
                    early <= started,
                    "the early forwarder was forked no later than the SessionStart's: {lines:?}"
                );
            }
            if let (Some(started), Some(grand)) = (ticks("first"), ticks("grand")) {
                assert!(
                    grand > started,
                    "the grandchild's forwarder was forked after the SessionStart's: {lines:?}"
                );
            }

            // The owner reads the review, acknowledges that version, and the agent's turn ends again.
            let acknowledgement: ReviewAcknowledgeResult = ctx
                .runtime
                .block_on(remote.mutate(
                    Method::ReviewAcknowledge,
                    ActionTarget {
                        environment_id: remote.environment_id(),
                        session_id: Nullable::some(session_id),
                        session_epoch: Nullable::some(SessionEpoch::V1),
                        application_instance_id: Nullable::null(),
                        agent_binding_revision: Nullable::null(),
                    },
                    &ReviewAcknowledgeParams {
                        session_id,
                        subject: review.subject.clone(),
                        version: review.current_version,
                    },
                ))
                .unwrap_or_else(|why| panic!("review.acknowledge: {why}"));
            assert!(
                !acknowledgement.review.outstanding,
                "the acknowledged version leaves nothing outstanding: {acknowledgement:?}"
            );
            let page = page_within(ctx, remote, session_id, |page| {
                page.reviews.iter().any(|review| !review.outstanding)
            });
            let acknowledged_read = acknowledged(session_id, &second, seen, &page);
            assert!(
                acknowledged_read.is_ok(),
                "the acknowledgement: {acknowledged_read:?}"
            );
            open_gate(ctx, "go");
            let later = page_within(ctx, remote, session_id, |page| {
                page.reviews
                    .iter()
                    .any(|review| review.current_version.get() > seen.version)
                    && page.changes.len() >= 2
            });
            let second_read = second_turn(session_id, &second, seen, &later);
            assert!(
                second_read.is_ok(),
                "the second end of the turn: {second_read:?}"
            );
            let again = second_read.expect("judged above");
            let finished = line_starting(&mut reader, "again ", "the second end");
            assert!(
                finished.contains(" exit=0 stderr=0 "),
                "the second forwarder was delivered cleanly: {finished}"
            );
            let registers_stop = std::fs::read_to_string(
                ctx.run
                    .home()
                    .join(".claude/skills/kalareach-channels/hooks/hooks.json"),
            )
            .is_ok_and(|hooks| hooks.contains("\"Stop\""));
            serde_json::json!({
                "arm": arm(ctx),
                "route": "typed claude: a copy of the shell, under the integration",
                "thread": second,
                "binding_revision": binding.binding_revision.get(),
                "versions": { "first": seen.version, "second": again.version },
                "outstanding": later.reviews[0].outstanding,
                "acknowledged_version": acknowledgement.review.acknowledged_version.0.map(|version| version.get()),
                "items": later.items.len(),
                "changes": later.changes.len(),
                "hook": { "package_registers_stop": registers_stop, "direct": true },
                "forwarders": lines,
                "stop": stopped,
                "turns": { "charged": 0, "submitted": 0 },
            })
        },
    );
}

/// The route as the case's own record names it.
fn arm(ctx: &Context) -> &'static str {
    match ctx.route {
        Route::StandIn => "stand-in",
        Route::Real(_) => "pinned build",
    }
}
