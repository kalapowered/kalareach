// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The machine's side of the connection: pairing, the list of phones, and the streams that phones
//! open (control, terminals, files, forwarded ports).

use crate::hub::{Hub, Who};
use kr_wire::{Call, Got, Phone, Why};
use serde::{Deserialize, Serialize};
use std::process::ExitCode;
use std::sync::Arc;
use tokio::sync::mpsc;

/// The connection to the phones.
#[derive(Clone)]
pub struct Link {}

/// What happens while a code is shown.
#[derive(Serialize, Deserialize)]
pub struct PairNews {}

/// Listens for phones. It doesn't fail just because the network is down.
pub async fn start(_hub: Arc<Hub>) -> anyhow::Result<Link> {
    Ok(Link {})
}

impl Link {
    /// Tells the phones to connect again in a moment.
    pub async fn stopping(&self) {}

    pub fn phones(&self) -> Vec<Phone> {
        Vec::new()
    }

    pub async fn remove(&self, _pairing: &str) -> Option<Phone> {
        None
    }

    /// Shows a code until a phone pairs with it or the receiver is dropped.
    pub fn pair(&self) -> mpsc::Receiver<PairNews> {
        mpsc::channel(1).1
    }

    /// The calls about phones.
    pub async fn call(&self, _who: &Who, _call: Call) -> Got {
        crate::agents::no(Why::Unsupported, "This version of kr can't do that yet.")
    }
}

/// `kr pair` in the terminal: draws the code and waits.
pub async fn show_pairing(_news: mpsc::Receiver<PairNews>) -> ExitCode {
    eprintln!("kr: pairing is not built yet");
    ExitCode::FAILURE
}
