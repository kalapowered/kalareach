// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use crate::model::Record;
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

/// Writes down a machine that this phone is about to be paired with, and gives what was there.
fn keep(shared: &Shared, paired: &Paired) -> Option<Record> {
    let id = paired.machine.to_string();
    // A machine that is paired again drops what it had for the old pairing.
    shared.push.lost(&shared.folder, &id);
    let mut record = Record::new(id.clone(), paired.name.clone(), paired.pairing.clone());
    record.unsure = true;
    let before = shared.update(|model| match model.machine(&id) {
        Some(old) => Some(std::mem::replace(old, record)),
        None => {
            model.machines.push(record);
            None
        }
    });
    shared.save_now();
    before
}

pub(crate) async fn pair(
    shared: Arc<Shared>,
    code: &str,
    listener: Arc<dyn PairListener>,
) -> Result<String, Trouble> {
    let code = Code::read(code).ok_or_else(|| Trouble::BadCode {
        text: "That isn't a KalaReach code. Scan or type the code that kr pair shows.".into(),
    })?;
    // Android tells of its network right at the start, which must not end a pairing.
    let _hold = shared.net.hold().await;
    let endpoint = shared.net.endpoint().await?;
    let about = About { name: shared.setup.phone.clone(), system: shared.setup.system.clone() };
    let step = |step| {
        listener.step(match step {
            Step::Looking => PairStep::Looking,
            Step::Connecting => PairStep::Connecting,
            Step::Checking => PairStep::Checking,
        });
    };
    let mut before = None;
    let written = |paired: &Paired| {
        before = Some((paired.machine.to_string(), keep(&shared, paired)));
        true
    };
    let paired = kr_net::pair(&endpoint, &code, &about, step, written).await;
    match paired {
        Ok(paired) => {
            let id = paired.machine.to_string();
            shared.update(|model| {
                if let Some(record) = model.machine(&id) {
                    record.unsure = false;
                }
            });
            connect(&shared, &id, &paired.name);
            listener.step(PairStep::Done { machine: id.clone(), name: paired.name });
            push::retry(&shared);
            Ok(id)
        }
        // The task for it finds out which it was, from the machine's first words.
        Err(error @ PairError::Unsure(_)) => {
            let PairError::Unsure(paired) = &error else { unreachable!("just matched") };
            connect(&shared, &paired.machine.to_string(), &paired.name);
            Err(Trouble::NoAnswer { text: error.to_string() })
        }
        Err(error) => {
            if let Some((id, before)) = before {
                shared.update(|model| {
                    model.machines.retain(|record| record.machine.id != id);
                    model.machines.extend(before);
                });
            }
            let text = error.to_string();
            Err(match error {
                PairError::NothingShowing | PairError::Wrong | PairError::Over => {
                    Trouble::BadCode { text }
                }
                PairError::Busy | PairError::Unreachable => Trouble::NoAnswer { text },
                _ => Trouble::Here { text },
            })
        }
    }
}

fn connect(shared: &Arc<Shared>, machine: &str, name: &str) {
    shared.not_leaving(machine);
    shared.name_machine(machine, name);
    shared.start_remote(machine, None);
}
