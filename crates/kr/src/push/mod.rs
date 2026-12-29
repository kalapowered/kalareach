// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! When to push what to which phone, the seal, and handing it to our server.

use crate::hub::Hub;
use std::sync::Arc;

/// Watches the hub and pushes to the phones that don't look.
pub async fn run(_hub: Arc<Hub>) {}
