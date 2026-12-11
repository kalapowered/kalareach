//! The course of one run: the steps that this run is allowed to take.
//!
//! The course is chosen from what the person said (`--skip` and `--yes`) and four facts of this
//! computer: the system, whether the person is in a desktop session, whether the computer has a
//! battery, and whether this process runs inside a KalaReach session. It runs no command and reads
//! no state, so nothing a step does can make it false. The opening prints a line for each step that
//! the course takes, and a step changes something only with the [`Go`] that the course gives it. A
//! step decides at its own time, from what it reads then, whether its work is done already.

use super::plan::{Plan, Step};
use super::steps::Host;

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

/// The steps that this run takes.
#[derive(Clone, Debug)]
pub struct Course {
    taken: Vec<Step>,
}

impl Course {
    /// Chooses the steps of the run from the person's options and the facts of `host`: those that
    /// the person did not skip, that the run answers yes to, and that apply on this system. A host
    /// that setup refuses has no course. Nothing is run and nothing is read.
    #[must_use]
    pub fn of(host: &Host, plan: &Plan) -> Self {
        if host.refusal().is_some() {
            return Self { taken: Vec::new() };
        }
        let wanted = |step: Step| !plan.skips(step) && plan.takes(step);
        // Only a run that asks signs in and pairs, and never inside a KalaReach session: `--yes`
        // and `--json` stop before both, and a session has no terminal outside itself.
        let asks = !plan.yes() && !host.in_session;
        // The host starts at boot only with both of its steps: the boot start itself, and
        // lingering, which lets the user services run before anyone signs in. Neither runs alone.
        let at_boot = !host.macos && wanted(Step::Boot) && wanted(Step::Linger);
        let taken = Step::ALL
            .into_iter()
            .filter(|step| match step {
                // The check reads and changes nothing, and is never taken.
                Step::Check => false,
                Step::Path
                | Step::Shell
                | Step::Startup
                | Step::Network
                | Step::Start
                | Step::Power
                | Step::Agents => wanted(*step),
                Step::Login => wanted(*step) && (host.macos || host.machine.desktop),
                Step::Boot | Step::Linger => at_boot,
                Step::Account | Step::Pair => asks && wanted(*step),
            })
            .collect();
        Self { taken }
    }

    /// Whether this run takes `step`: the opening has a line for it, and the step may change
    /// something.
    #[must_use]
    pub fn takes(&self, step: Step) -> bool {
        self.taken.contains(&step)
    }

    /// The right to change something in `step`, where the course took it.
    pub(super) fn go(&self, step: Step) -> Option<Go> {
        self.takes(step).then_some(Go(()))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use kr_shell_integration::host::startup::HomeLayout;

    use super::*;
    use crate::setup::start::Machine;
    use crate::setup::steps::Environment;

    /// A Linux host with a desktop session or none, in no KalaReach session.
    fn linux(desktop: bool) -> Host {
        let home = PathBuf::from("/home/someone");
        Host {
            home: home.clone(),
            shell: None,
            layout: HomeLayout {
                home,
                zdotdir: None,
                xdg_config_home: None,
                powershell: None,
            },
            search_path: Vec::new(),
            kr_directory: PathBuf::from("/home/someone/kr/bin"),
            in_store: true,
            state_root: PathBuf::from("/home/someone/state"),
            environment: Environment::Recorded,
            root: false,
            macos: false,
            supported: true,
            in_session: false,
            machine: Machine {
                battery: false,
                desktop,
                remote: false,
                uid: 1000,
            },
            telling: None,
        }
    }

    #[test]
    fn only_a_step_that_the_run_takes_is_given_the_right_to_change_something() {
        // The person skipped the search path: it gets no right, and a step that the run takes does.
        let skipped = Plan::new(&["path".to_owned()], false).expect("a plan");
        let course = Course::of(&linux(false), &skipped);
        assert!(course.go(Step::Path).is_none(), "a skipped step");
        assert!(
            course.go(Step::Shell).is_some(),
            "a step that the run takes"
        );
        // A server has no login item, and the check reads and changes nothing.
        assert!(
            course.go(Step::Login).is_none(),
            "a step that does not apply"
        );
        assert!(course.go(Step::Check).is_none(), "the check");
        // `--yes` answers no to the steps that start the host by itself or change the power
        // policy, and it stops before the sign-in and the pairing.
        let by_yes = Plan::new(&[], true).expect("a plan");
        let course = Course::of(&linux(true), &by_yes);
        for step in [
            Step::Login,
            Step::Boot,
            Step::Linger,
            Step::Power,
            Step::Account,
            Step::Pair,
        ] {
            assert!(course.go(step).is_none(), "{step:?} under --yes");
        }
        assert!(course.go(Step::Start).is_some(), "a step that --yes takes");
    }
}
