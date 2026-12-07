//! The steps of `kr setup`, which of them run, what each one came to, and the record that later
//! commands read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kr_client::shown::Shown;
use serde::{Deserialize, Serialize};

/// One step of the guided run. The steps run in the order they are listed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    /// Read the system, the program store and whether Git is there.
    Check,
    /// Put `kr` on the search path.
    Path,
    /// Add the shell entry.
    Shell,
    /// Choose how the host starts.
    Startup,
    /// Join the network.
    Network,
    /// Start the host's daemon.
    Start,
    /// Start the host when the person signs in.
    Login,
    /// Connect the agents found on the search path.
    Agents,
    /// Add the terminal profile.
    Terminal,
    /// Pair the first phone.
    Pair,
}

impl Step {
    /// Every step, in the order they run.
    pub const ALL: [Self; 10] = [
        Self::Check,
        Self::Path,
        Self::Shell,
        Self::Startup,
        Self::Network,
        Self::Start,
        Self::Login,
        Self::Agents,
        Self::Terminal,
        Self::Pair,
    ];

    /// The name `--skip` takes and `setup.json` records.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Path => "path",
            Self::Shell => "shell",
            Self::Startup => "startup",
            Self::Network => "network",
            Self::Login => "login",
            Self::Start => "start",
            Self::Agents => "agents",
            Self::Terminal => "terminal",
            Self::Pair => "pair",
        }
    }

    /// The step a `--skip` name stands for.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|step| step.id() == id)
    }

    /// What the step is called in the run.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Check => "Check this system",
            Self::Path => "Put kr on your search path",
            Self::Shell => "Set up the shell entry",
            Self::Startup => "Choose how the host starts",
            Self::Network => "Join the network",
            Self::Login => "Start the host when you sign in",
            Self::Start => "Start the host",
            Self::Agents => "Connect your agents",
            Self::Terminal => "Add the terminal profile",
            Self::Pair => "Pair your phone",
        }
    }

    /// What the step does, in one line, said before it does it.
    #[must_use]
    pub const fn does(self) -> &'static str {
        match self {
            Self::Check => {
                "Reads the system, the program store and whether Git is installed. Changes nothing."
            }
            Self::Path => {
                "Adds one marked block to your shell's profile, so that a new terminal finds `kr`."
            }
            Self::Shell => {
                "Runs `kr shell install`: one marked entry in your shell's startup files."
            }
            Self::Startup => {
                "Runs `kr host startup --set standalone`: `kr new` starts the host's daemon itself."
            }
            Self::Network => {
                "Runs `kr host network --join`: reads the service's description and writes the relay and discovery settings."
            }
            Self::Login => "Installs the login item that starts the host when you sign in.",
            Self::Start => "Starts the host's daemon with no session.",
            Self::Agents => {
                "Runs `kr skill install` at user scope for `claude` and `codex`, where your search path has them."
            }
            Self::Terminal => {
                "Runs `kr host terminal-profile install` for each supported terminal program you have: each new window becomes a session."
            }
            Self::Pair => {
                "Shows how to get the phone app, waits for Enter, then runs `kr pair`: the pairing code and the value to compare."
            }
        }
    }

    /// Whether the step asks before it changes anything.
    #[must_use]
    pub const fn asks(self) -> bool {
        matches!(
            self,
            Self::Path
                | Self::Shell
                | Self::Startup
                | Self::Network
                | Self::Agents
                | Self::Terminal
        )
    }

    /// The answer a question of this step has when the person only presses return, and the answer
    /// `--yes` gives it.
    #[must_use]
    pub const fn default_yes(self) -> bool {
        !matches!(self, Self::Terminal)
    }

    /// Whether this build leaves the step to a later part.
    #[must_use]
    pub const fn comes_later(self) -> bool {
        matches!(self, Self::Login | Self::Start)
    }
}

/// What one step came to.
#[derive(Clone, Debug)]
pub enum Outcome {
    /// The step changed something, and said what.
    Done,
    /// The step found its work already done and changed nothing.
    AlreadyDone,
    /// The person named the step in `--skip`.
    Skipped,
    /// The person answered no, or the answer `--yes` gives to this question is no.
    Declined,
    /// The step had nothing to work on.
    NotNeeded,
    /// The step could not finish yet, and says what to run later. The run still succeeds.
    Pending(Shown),
    /// The step failed. The run fails.
    Failed(Shown),
    /// This build leaves the step to a later part.
    Later,
    /// The run refused to start, and nothing was changed.
    Refused(Shown),
}

impl Outcome {
    /// The word that names the outcome in the run and in `--json`.
    #[must_use]
    pub const fn word(&self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::AlreadyDone => "already done",
            Self::Skipped => "skipped",
            Self::Declined => "declined",
            Self::NotNeeded => "nothing to do",
            Self::Pending(_) => "not done yet",
            Self::Failed(_) => "failed",
            Self::Later => "comes with the next part",
            Self::Refused(_) => "refused",
        }
    }

    /// What the outcome adds to its word, where it adds anything.
    #[must_use]
    pub const fn detail(&self) -> Option<&Shown> {
        match self {
            Self::Pending(detail) | Self::Failed(detail) | Self::Refused(detail) => Some(detail),
            _ => None,
        }
    }

    /// Whether the outcome fails the run.
    #[must_use]
    pub const fn fails(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::Refused(_))
    }

    /// Whether the step's work stands after this outcome.
    #[must_use]
    pub const fn holds(&self) -> bool {
        matches!(self, Self::Done | Self::AlreadyDone)
    }
}

/// Which steps run, and whether the questions are asked.
#[derive(Clone, Debug)]
pub struct Plan {
    skipped: Vec<Step>,
    yes: bool,
}

impl Plan {
    /// Reads the `--skip` names and `--yes`.
    ///
    /// # Errors
    ///
    /// Refuses a name that is not a step, and says which names are.
    pub fn new(skip: &[String], yes: bool) -> Result<Self, Shown> {
        let mut skipped = Vec::new();
        for name in skip {
            match Step::from_id(name) {
                Some(step) => skipped.push(step),
                None => {
                    return Err(Shown::said(
                        "--skip names something that is not a step; the steps are check, path, \
                         shell, startup, network, login, start, agents, terminal and pair",
                    ));
                }
            }
        }
        Ok(Self { skipped, yes })
    }

    /// Whether the person skipped `step`.
    #[must_use]
    pub fn skips(&self, step: Step) -> bool {
        self.skipped.contains(&step)
    }

    /// Whether every question takes its default answer without asking.
    #[must_use]
    pub const fn yes(&self) -> bool {
        self.yes
    }
}

/// What setup recorded in the state directory: the steps whose work stands, and the profile file
/// that holds the search path block. It is a summary for the person and for "already done"; no
/// removal works from it, because each integration keeps a record of its own.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// The record's format.
    #[serde(default)]
    pub version: u32,
    /// The steps whose work stands, each with the word of its outcome.
    #[serde(default)]
    pub steps: BTreeMap<String, String>,
    /// The profile file that holds the search path block.
    #[serde(default)]
    pub path_file: Option<PathBuf>,
}

impl Record {
    /// The file the record is kept in, in the state directory.
    pub const FILE: &'static str = "setup.json";

    /// Reads the record. A record that is missing or cannot be read is an empty one.
    #[must_use]
    pub fn read(state_root: &Path) -> Self {
        std::fs::read(state_root.join(Self::FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Writes the record, whole, and replaces the old one in one step.
    ///
    /// # Errors
    ///
    /// Says that the record could not be written.
    pub fn write(&self, state_root: &Path) -> Result<(), Shown> {
        let bytes = serde_json::to_vec(self)
            .map_err(|_| Shown::said("the setup record could not be made"))?;
        let partial = state_root.join("setup.json.partial");
        // The state directory is the host's own, owner only; a first run may be the first to make it.
        kr_ipc::paths::create_dir_all_owner_only(state_root)
            .and_then(|()| std::fs::write(&partial, bytes))
            .and_then(|()| std::fs::rename(&partial, state_root.join(Self::FILE)))
            .map_err(|_| Shown::said("the setup record could not be written"))
    }

    /// Whether the record says the step's work stands.
    #[must_use]
    pub fn holds(&self, step: Step) -> bool {
        self.steps.contains_key(step.id())
    }

    /// Notes what a step came to: a step whose work stands is recorded, and one that came to
    /// anything else keeps the record it had.
    pub fn note(&mut self, step: Step, outcome: &Outcome) {
        if outcome.holds() {
            self.version = 1;
            self.steps
                .insert(step.id().to_owned(), outcome.word().to_owned());
        }
    }
}

kr_client::debug_as_name!(Record);
