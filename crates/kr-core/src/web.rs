// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

/// A port of a machine, on this phone, until it is dropped.
#[derive(uniffi::Object)]
pub struct WebApp {}

#[uniffi::export]
impl WebApp {
    /// "http://localhost:5173/"
    pub fn url(&self) -> String {
        String::new()
    }

    pub fn stop(&self) {}
}
