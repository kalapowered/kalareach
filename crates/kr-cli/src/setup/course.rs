//! The course of one run: the steps that this run will take, read once from the computer before any
//! step runs.
//!
//! The opening prints a line for each step of the course, and the run takes exactly those steps and
//! no other. A step that changes something can do so only with the [`Go`] that the course gives it,
//! and the course gives one only to a step that it took, so a step that the opening did not name has
//! no way to change anything. A step that is not taken still runs its reads, because what it finds
//! (a start that stands, a setting that could not be read) is part of what the run says.

use super::plan::{Plan, Record, Step};
use super::steps::{
    Agent, Host, Surface, Unread, agents_to_connect, devices_paired, path_has_work, shell_has_work,
    sign_in_has_work, startup_has_work,
};
use super::{login, start};

/// The right of a step to change something in this run. Only a [`Course`] makes one, and only for a
/// step that it took. The two calls that change something outside a command of this program (the
/// search path's write and the pairing's attach) take one, so that the types hold the law.
#[derive(Clone, Copy)]
pub struct Go(());

#[cfg(feature = "testing")]
impl Go {
    /// A right for the cases that drive the search path's writer alone, with no course. It exists
    /// under the `testing` feature only: a released program holds no way to make this right but the
    /// course's own.
    #[must_use]
    pub const fn for_the_writer_alone() -> Self {
        Self(())
    }
}

/// What the course does about a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    /// The step changes something in this run: the opening has a line for it.
    Takes,
    /// An earlier run did this step's work and the work is absent now: the person turned it off, and
    /// the run leaves it off.
    TurnedOff,
    /// The step changes nothing in this run. It still reads, and says what it finds.
    Leaves,
}

/// What the course read of the devices that are paired.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Devices {
    /// The list was read, or could not be read: then what the read wrote on its errors.
    Read(Result<bool, Unread>),
    /// No daemon answers yet and this run starts it: the list is read after the start.
    AfterStart,
    /// No list was read: this run asks nothing, no daemon answers, or no pairing applies.
    NotRead,
}

/// The steps that this run takes, and what the course read to choose them.
#[derive(Clone, Debug)]
pub struct Course {
    parts: Vec<(Step, Part)>,
    agents: Vec<Agent>,
    devices: Devices,
    /// Where a daemon answers and the account could not be read: what the read wrote on its
    /// errors. The run starts no sign-in.
    account_unread: Option<Unread>,
}

impl Course {
    /// Reads the computer once, with commands that only read, and chooses the steps that this run
    /// takes: those that the person did not skip, that the run answers yes to, and that have work
    /// left. A host that setup refuses has no course.
    #[must_use]
    pub fn read(host: &Host, plan: &Plan, record: &Record, surface: &dyn Surface) -> Self {
        let mut course = Self {
            parts: Step::ALL.map(|step| (step, Part::Leaves)).to_vec(),
            agents: Vec::new(),
            devices: Devices::NotRead,
            account_unread: None,
        };
        if host.refusal().is_some() {
            return course;
        }
        let wanted = |step: Step| !plan.skips(step) && plan.takes(step);
        // Only a run that asks signs in and pairs: `--yes` and `--json` stop before both.
        let asks = !plan.yes();
        // A step whose work the record shows an earlier run did, and which has work again, was
        // turned off by the person. The agents, the start, the sign-in and the pairing are not
        // turned off: each run is meant to bring them about.
        let judge = |step: Step, can_be_turned_off: bool, has_work: &dyn Fn() -> bool| {
            if !wanted(step) || !has_work() {
                Part::Leaves
            } else if can_be_turned_off && record.holds(step) {
                Part::TurnedOff
            } else {
                Part::Takes
            }
        };
        course.set(Step::Path, judge(Step::Path, true, &|| path_has_work(host)));
        course.set(
            Step::Shell,
            judge(Step::Shell, true, &|| shell_has_work(surface)),
        );
        course.set(
            Step::Startup,
            judge(Step::Startup, false, &|| startup_has_work(host, surface)),
        );
        course.set(
            Step::Network,
            if wanted(Step::Network) && !record.holds(Step::Network) {
                Part::Takes
            } else {
                Part::Leaves
            },
        );
        let daemon = start::daemon_answers(host, surface);
        let starting = wanted(Step::Start);
        course.set(Step::Start, judge(Step::Start, false, &|| !daemon));
        course.set(
            Step::Login,
            judge(Step::Login, true, &|| {
                login::login_item_has_work(host, surface)
            }),
        );
        // The host starts at boot only with both of its steps: the boot start itself, and lingering,
        // which lets the user services run before anyone signs in. Neither runs alone, so the pair
        // is judged as one: where it has work, the person turned it off only if the record holds a
        // half whose work is absent now. A boot start whose lingering failed is taken again, and
        // its lingering with it.
        let boot_work = wanted(Step::Boot)
            && wanted(Step::Linger)
            && login::boot_has_work(host, surface, starting);
        let pair = if !boot_work {
            Part::Leaves
        } else if login::boot_pair_turned_off(host, surface, record) {
            Part::TurnedOff
        } else {
            Part::Takes
        };
        course.set(Step::Boot, pair);
        course.set(Step::Linger, pair);
        course.set(
            Step::Power,
            judge(Step::Power, true, &|| {
                login::keep_awake_has_work(host, surface, daemon, starting)
            }),
        );
        if wanted(Step::Agents) {
            course.agents = agents_to_connect(host, surface);
            if !course.agents.is_empty() {
                course.set(Step::Agents, Part::Takes);
            }
        }
        // The sign-in and the pairing are in the course only where the run does them: each step's
        // own conditions decide, and the account is read once, here, where the daemon answers.
        // Nothing is read of the devices where no daemon answers: a host that is not running has no
        // list to read.
        if asks && wanted(Step::Account) {
            match sign_in_has_work(host, surface, daemon, starting) {
                Ok(true) => course.set(Step::Account, Part::Takes),
                Ok(false) => {}
                Err(why) => course.account_unread = Some(why),
            }
        }
        if asks && wanted(Step::Pair) && !host.in_session {
            if daemon {
                let paired = devices_paired(surface);
                let to_pair = paired == Ok(false);
                course.devices = Devices::Read(paired);
                if to_pair {
                    course.set(Step::Pair, Part::Takes);
                }
            } else if starting {
                course.devices = Devices::AfterStart;
                course.set(Step::Pair, Part::Takes);
            }
        }
        course
    }

    fn set(&mut self, step: Step, part: Part) {
        if let Some(entry) = self.parts.iter_mut().find(|(one, _)| *one == step) {
            entry.1 = part;
        }
    }

    fn part(&self, step: Step) -> Part {
        self.parts
            .iter()
            .find(|(one, _)| *one == step)
            .map_or(Part::Leaves, |(_, part)| *part)
    }

    /// Whether this run takes `step`: it changes something, and the opening has a line for it.
    #[must_use]
    pub fn takes(&self, step: Step) -> bool {
        self.part(step) == Part::Takes
    }

    /// Whether the run leaves `step` off because the person turned it off after an earlier run.
    pub(super) fn left_off(&self, step: Step) -> bool {
        self.part(step) == Part::TurnedOff
    }

    /// The right to change something in `step`, where the course took it.
    pub(super) fn go(&self, step: Step) -> Option<Go> {
        self.takes(step).then_some(Go(()))
    }

    /// Whether the course takes no step: the run changes nothing and asks nothing.
    #[must_use]
    pub fn changes_nothing(&self) -> bool {
        !self.parts.iter().any(|(_, part)| *part == Part::Takes)
    }

    /// The agents that the run connects.
    pub(super) fn agents(&self) -> &[Agent] {
        &self.agents
    }

    /// What the course read of the devices that are paired.
    pub(super) const fn devices(&self) -> &Devices {
        &self.devices
    }

    /// Where the course tried to read which devices are paired and could not: what the read wrote
    /// on its errors.
    pub(super) const fn devices_unread(&self) -> Option<&Unread> {
        match &self.devices {
            Devices::Read(Err(why)) => Some(why),
            _ => None,
        }
    }

    /// Where the course tried to read this computer's account, where a daemon answers, and could
    /// not: what the read wrote on its errors.
    pub(super) const fn account_unread(&self) -> Option<&Unread> {
        self.account_unread.as_ref()
    }
}
