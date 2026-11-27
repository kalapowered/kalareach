//! The facts that hold in a contained run, and the stop that follows when one does not.
//!
//! The containment tool is not in the repository at this head. A contained run has `bwrap` as the
//! first process of a new process namespace, and the program's own process is a child of it. The
//! run has a read-only file `/contained-id` that holds a line `policy-sha256=<hash>`, and the
//! variable `KR_CONTAINED_HASH` holds that hash: the check compares the variable with that line and
//! does not hash the file. This file holds the facts that such a run has and the stop for a
//! program that finds one missing; the cases here decide each fact by values and send no signal.
//!
//! A program that sends a real signal checks these first. Each fact is a condition on the first
//! process of the program's namespace and on the numbers of the program's own process. The check
//! itself, [`facts_of`], is a pure function of what was read, so the cases decide it by values; the
//! reading, [`Inputs::read`], takes the program's own numbers from the door's reader of them and
//! holds no read of a group or session of its own.
//!
//! A program for which a fact does not hold stops with exit 78 and one line on the error stream, written
//! directly: the print macros of a case are captured by the test library, and the exit that
//! follows would drop what they captured.

use std::io::Write as _;

use kr_ipc::signal::testing::Own;

/// Which process of the program checks: the case's own process, or the helper it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The program itself, run by the containment tool: it leads its group and its session.
    Test,
    /// A helper the program starts: it leads a group inside the program's session.
    Helper,
}

/// A fact that does not hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fact {
    /// This is not Linux.
    Platform,
    /// The first process is not the containment tool's.
    Pid1Name,
    /// The identity file of the run is missing, not on a read-only mount, or not this run's.
    ContainedId,
    /// The first process's group and session do not both read 1.
    Pid1Groups,
    /// The program does not lead its own group and session.
    OwnNumbers,
    /// The program's parent is not the first process.
    ParentIs1,
    /// The helper does not lead its own group inside its parent's session.
    HelperNumbers,
}

impl Fact {
    /// The name the stop line gives the fact.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Platform => "platform",
            Self::Pid1Name => "pid-1-name",
            Self::ContainedId => "contained-id",
            Self::Pid1Groups => "pid-1-groups",
            Self::OwnNumbers => "own-numbers",
            Self::ParentIs1 => "parent-is-1",
            Self::HelperNumbers => "helper-numbers",
        }
    }
}

const FACTS: [Fact; 7] = [
    Fact::Platform,
    Fact::Pid1Name,
    Fact::ContainedId,
    Fact::Pid1Groups,
    Fact::OwnNumbers,
    Fact::ParentIs1,
    Fact::HelperNumbers,
];

/// The identity file of the run, as it was read.
#[derive(Clone, Debug)]
pub struct ContainedId {
    /// Whether the file is on a read-only mount.
    pub read_only: bool,
    /// What the file says: one `name=value` pair to a line.
    pub text: String,
}

/// Everything the facts are decided from.
#[derive(Clone, Debug)]
pub struct Inputs {
    /// Whether this is Linux.
    pub linux: bool,
    /// The name of the first process, when it could be read.
    pub pid_1_name: Option<String>,
    /// The identity file of the run, when it exists.
    pub contained_id: Option<ContainedId>,
    /// The hash that the run was given, when it was given one.
    pub expected_hash: Option<String>,
    /// The group and the session of the first process, when they could be read.
    pub pid_1_groups: Option<(i64, i64)>,
    /// This process's group, when it is a number of this namespace.
    pub group: Option<u32>,
    /// This process's session, when it is a number of this namespace.
    pub session: Option<u32>,
    /// This process's number.
    pub process: u32,
    /// This process's parent.
    pub parent: u32,
}

/// Whether the identity file is on a read-only mount and names the hash that the run was given.
fn contained_id_holds(inputs: &Inputs) -> bool {
    let (Some(id), Some(expected)) = (&inputs.contained_id, &inputs.expected_hash) else {
        return false;
    };
    id.read_only
        && !expected.is_empty()
        && id
            .text
            .lines()
            .any(|line| line.strip_prefix("policy-sha256=") == Some(expected.as_str()))
}

/// The first fact that does not hold for `role`, in the order that this function checks them, or
/// none.
pub fn facts_of(inputs: &Inputs, role: Role) -> Result<(), Fact> {
    if !inputs.linux {
        return Err(Fact::Platform);
    }
    if inputs.pid_1_name.as_deref() != Some("bwrap") {
        return Err(Fact::Pid1Name);
    }
    if !contained_id_holds(inputs) {
        return Err(Fact::ContainedId);
    }
    if inputs.pid_1_groups != Some((1, 1)) {
        return Err(Fact::Pid1Groups);
    }
    let process = Some(inputs.process);
    match role {
        Role::Test => {
            if inputs.group != process || inputs.session != process {
                return Err(Fact::OwnNumbers);
            }
            if inputs.parent != 1 {
                return Err(Fact::ParentIs1);
            }
        }
        Role::Helper => {
            if inputs.group != process
                || inputs.session != Some(inputs.parent)
                || inputs.parent == 1
            {
                return Err(Fact::HelperNumbers);
            }
        }
    }
    Ok(())
}

/// The fields 5 and 6 of a `/proc/<pid>/stat` line: the group and the session. The command name
/// may hold spaces and brackets, so the fields are counted from after its last closing bracket.
fn groups_of_stat(stat: &str) -> Option<(i64, i64)> {
    let after = &stat[stat.rfind(')')? + 1..];
    let mut fields = after.split_whitespace().skip(2);
    let group = fields.next()?.parse().ok()?;
    let session = fields.next()?.parse().ok()?;
    Some((group, session))
}

#[cfg(target_os = "linux")]
fn on_a_read_only_mount(path: &str) -> bool {
    rustix::fs::statvfs(path)
        .is_ok_and(|mount| mount.f_flag.contains(rustix::fs::StatVfsMountFlags::RDONLY))
}

#[cfg(not(target_os = "linux"))]
fn on_a_read_only_mount(_path: &str) -> bool {
    false
}

impl Inputs {
    /// Reads the facts' inputs from this process and its surroundings.
    pub fn read() -> Self {
        let own = Own::read();
        Self {
            linux: cfg!(target_os = "linux"),
            pid_1_name: std::fs::read_to_string("/proc/1/comm")
                .ok()
                .map(|name| name.trim().to_owned()),
            contained_id: std::fs::read_to_string("/contained-id")
                .ok()
                .map(|text| ContainedId {
                    read_only: on_a_read_only_mount("/contained-id"),
                    text,
                }),
            expected_hash: std::env::var("KR_CONTAINED_HASH").ok(),
            pid_1_groups: std::fs::read_to_string("/proc/1/stat")
                .ok()
                .and_then(|stat| groups_of_stat(&stat)),
            group: own.group().number(),
            session: own.session().number(),
            process: own.process(),
            parent: std::os::unix::process::parent_id(),
        }
    }
}

/// The line a stopped program writes for `fact`.
fn stop_line(fact: Fact) -> String {
    format!(
        "signal_door: stopped, a containment fact does not hold: {}\n",
        fact.name()
    )
}

/// Stops this process with exit 78 and the stop line, unless every fact holds for `role`.
pub fn require_container(role: Role) {
    if let Err(fact) = facts_of(&Inputs::read(), role) {
        let mut error = std::io::stderr();
        let _ = error.write_all(stop_line(fact).as_bytes());
        let _ = error.flush();
        std::process::exit(78);
    }
}

/// What a program that started a helper makes of the helper's end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Met {
    /// The helper ended well.
    Passed,
    /// The helper stopped for this fact, with the stop line.
    Stop(Fact),
    /// The helper failed, for this reason.
    Failed(String),
}

/// Reads the end of a helper: a stop only for exit 78 with one line of the stop form on its error
/// stream, and a failure for exit 78 with anything else and for every other non-zero code.
pub fn meet_helper(code: i32, stderr: &str) -> Met {
    match code {
        0 => Met::Passed,
        78 => FACTS
            .iter()
            .find(|fact| stderr == stop_line(**fact))
            .map_or_else(
                || Met::Failed("the helper exited 78 with no stop line".to_owned()),
                |fact| Met::Stop(*fact),
            ),
        other => Met::Failed(format!("the helper exited {other}")),
    }
}
