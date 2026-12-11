//! Handing a web address to the phone.
//!
//! On Android the address goes to the person's default browser, found afresh at every call; on iOS
//! it is shown in the system's Safari view inside the application. Both are this application's own
//! platform code, never the opener plugin, which parses the address again and reports no failure.
//!
//! The answer is one of three fixed kinds. Nothing here keeps an exception's text, an error's string
//! or the address: each of them names the host, and none reaches the page or a log. A desktop hands
//! nothing over.

use serde::Deserialize;
use tauri::{AppHandle, Runtime};

/// What handing an address over came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandOff {
    /// The system took the address: the default browser was started, or the Safari view was shown.
    /// It does not say that the page loaded.
    Taken,
    /// The phone has no default browser that takes the address. Android gives this kind where the
    /// system's choice for a web address is none, its chooser, a forward to another profile, an
    /// activity that cannot be used (not exported, disabled, suspended, or not among the listed
    /// matches), or an application that takes some web addresses and not every one. iOS never gives
    /// this kind.
    NoBrowser,
    /// The browser found could not be started, the system refused, or this device hands nothing
    /// over.
    Refused,
}

/// Hands `href` to the phone's browser, once.
#[cfg_attr(not(mobile), allow(clippy::unused_async))]
pub async fn hand_off<R: Runtime>(app: &AppHandle<R>, href: &str) -> HandOff {
    #[cfg(mobile)]
    {
        use serde::Serialize;
        use tauri::Manager as _;

        #[derive(Serialize)]
        struct Arguments<'a> {
            href: &'a str,
        }
        #[derive(Deserialize)]
        struct Answer {
            result: HandOff,
        }
        let platform = app.state::<crate::Platform<R>>();
        match platform
            .call::<Answer>("openLink", Arguments { href })
            .await
        {
            Ok(answer) => answer.result,
            // The platform's own words are dropped: they may name the host.
            Err(_) => HandOff::Refused,
        }
    }
    #[cfg(not(mobile))]
    {
        let _ = (app, href);
        HandOff::Refused
    }
}
