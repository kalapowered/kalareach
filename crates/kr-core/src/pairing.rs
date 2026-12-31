// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use crate::account;
use crate::model::{Network, Record};
use crate::push;
use crate::shared::Shared;
use crate::trouble::Trouble;
use kr_net::{About, Code, PairError, Paired, Step};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PairStep {
    /// Asks our server which machine shows this code.
    Looking,
    Connecting,
    /// Both sides prove that they know the code.
    Checking,
    Done {
        machine: String,
        name: String,
    },
}

#[uniffi::export(with_foreign)]
pub trait PairListener: Send + Sync {
    fn step(&self, step: PairStep);
}

/// Writes down a machine that this phone is about to be paired with, and gives what was there and
/// whether it is safely written.
pub(crate) fn keep(shared: &Shared, paired: &Paired) -> (Option<Record>, bool) {
    let id = paired.machine.to_string();
    // A machine that is paired again drops what it had for the old pairing.
    shared.push.lost(&shared.folder, &id);
    let mut record = Record::new(id.clone(), paired.name.clone(), paired.pairing.clone());
    record.unsure = true;
    let before = shared.update(|model| match model.machine(&id) {
        Some(old) => {
            record.network = old.network;
            Some(std::mem::replace(old, record))
        }
        None => {
            // Its reply then says of the others too that there is a network after all.
            if model.offline {
                record.network = Network::Gone;
            }
            model.machines.push(record);
            None
        }
    });
    let saved = shared.save_now();
    (before, saved)
}

pub(crate) async fn pair(
    shared: Arc<Shared>,
    code: &str,
    listener: Arc<dyn PairListener>,
) -> Result<String, Trouble> {
    let scanned = Code::is_link(code);
    let code = Code::read(code).ok_or_else(|| Trouble::BadCode {
        text: "That isn't a KalaReach code. Scan or type the code that kr pair shows.".into(),
    })?;
    // Android tells of its network right at the start, which must not end a pairing.
    let _hold = shared.net.hold().await;
    let endpoint = shared.net.endpoint().await?;
    let about = About { name: shared.setup.phone.clone(), system: shared.setup.system.clone() };
    let step = |step| {
        let step = match step {
            Step::Looking => PairStep::Looking,
            Step::Connecting => PairStep::Connecting,
            Step::Checking => PairStep::Checking,
        };
        // The app may take its time.
        tokio::task::block_in_place(|| listener.step(step));
    };
    let mut connect = Connect { shared: &shared, kept: None };
    let mut before = None;
    let written = |paired: &Paired| {
        let (old, saved) = keep(&shared, paired);
        before = Some((paired.machine.to_string(), old));
        if saved {
            connect.kept = Some((paired.machine.to_string(), paired.name.clone()));
        }
        saved
    };
    let paired = kr_net::pair(&endpoint, &code, &about, step, written).await;
    match paired {
        Ok(paired) => {
            let id = paired.machine.to_string();
            shared.update(|model| {
                // A task for an earlier pairing may have been told meanwhile that the machine
                // doesn't know this phone.
                if model.machine(&id).is_none() {
                    let record = Record::new(id.clone(), paired.name.clone(), paired.pairing);
                    model.machines.push(record);
                }
                if let Some(record) = model.machine(&id) {
                    record.unsure = false;
                    record.removed = false;
                }
            });
            drop(connect);
            account::let_in_again(&shared, &id);
            listener.step(PairStep::Done { machine: id.clone(), name: paired.name });
            push::retry(&shared);
            Ok(id)
        }
        // The task for it finds out which it was, from the machine's first words.
        Err(error @ PairError::Unsure(_)) => Err(Trouble::NoAnswer { text: error.to_string() }),
        Err(error) => {
            connect.kept = None;
            if let Some((id, before)) = before {
                shared.update(|model| {
                    // The phone's network may have changed since.
                    let network = model.machine(&id).map(|record| record.network);
                    model.machines.retain(|record| record.machine.id != id);
                    let network = network.unwrap_or_default();
                    model.machines.extend(before.map(|old| Record { network, ..old }));
                });
                account::tell(&shared);
            }
            let text = match error {
                // Nobody typed a scanned code, so no capital can have gone astray: it is over.
                PairError::NothingShowing | PairError::Wrong if scanned => {
                    PairError::Over.to_string()
                }
                _ => error.to_string(),
            };
            Err(match error {
                PairError::NothingShowing
                | PairError::Wrong
                | PairError::Over
                | PairError::Used => Trouble::BadCode { text },
                PairError::Busy | PairError::Unreachable | PairError::TooMany => {
                    Trouble::NoAnswer { text }
                }
                _ => Trouble::Here { text },
            })
        }
    }
}

/// Starts the task for a machine that was written down, also when the app stops waiting for the
/// pairing halfway: the machine may have kept this phone by then.
pub(crate) struct Connect<'a> {
    pub(crate) shared: &'a Arc<Shared>,
    /// The machine's id and name.
    pub(crate) kept: Option<(String, String)>,
}

impl Drop for Connect<'_> {
    fn drop(&mut self) {
        if let Some((machine, name)) = self.kept.take() {
            connect(self.shared, &machine, &name);
        }
    }
}

pub(crate) fn connect(shared: &Arc<Shared>, machine: &str, name: &str) {
    shared.not_leaving(machine);
    shared.name_machine(machine, name);
    shared.start_remote(machine);
}
