//! Reading a QR code from the camera or from a picture.
//!
//! A direct invitation's QR code holds the invitation's whole secret, so it is read in native code
//! and the text goes from the phone's own half to Rust and no further than native code: the page is
//! told that an invitation was found, never what it says. The camera shows its own full-screen
//! scanner, and the picture comes from the system's picker, which hands this application only the
//! picture the person chose.
//!
//! The attachment picker's camera asks the same plugin whether the system lets this application use
//! the camera, so a refusal is told to the person and never left as a picker that does nothing.
//!
//! Both decode with the platform's own detector (Vision on iOS, ZXing on Android) and answer one of
//! five things: the text of the code, that the person closed the scanner or the picker, that the
//! picture shows no code, that the camera is not allowed, or that the camera could not be started or
//! the picture opened.
//!
//! Only phones read a code. A desktop answers that it offers neither source.

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Runtime};
use zeroize::Zeroizing;

use crate::PlatformError;

/// What reading a code came to.
#[derive(PartialEq, Eq)]
pub enum Scan {
    /// The text of the code. This copy clears itself when it is dropped; the copies the platform
    /// and the serialiser made on the way to it do not.
    Text(Zeroizing<String>),
    /// The person closed the scanner or the picker without choosing.
    Cancelled,
    /// The picture the person chose shows no QR code.
    NoCode,
    /// The camera is not allowed to this application.
    CameraDenied,
    /// The camera could not be started, or the picture could not be opened.
    Failed,
}

/// What a reading says of itself when something prints it: which reading it is, and never the
/// text of a code, which holds an invitation's secret.
impl std::fmt::Debug for Scan {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Text(_) => "Text(..)",
            Self::Cancelled => "Cancelled",
            Self::NoCode => "NoCode",
            Self::CameraDenied => "CameraDenied",
            Self::Failed => "Failed",
        })
    }
}

/// Which sources this device reads a code from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Sources {
    /// The device has a camera the scanner can use.
    pub camera: bool,
    /// The device offers a picker for pictures.
    pub photo: bool,
}

/// What the system says of this application's use of the camera.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraAccess {
    /// The person allowed it.
    Granted,
    /// The system has not been asked, or will ask again when the camera is first used.
    Prompt,
    /// The person refused it, or a policy does: the system asks no more, and only the settings page
    /// can allow it.
    Denied,
}

/// What the native half answers to a question about the camera's permission.
#[cfg(any(mobile, test))]
#[derive(Deserialize)]
struct AccessAnswer {
    access: CameraAccess,
}

/// What the native half answers to a request to read a code.
#[derive(Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum Answer {
    Text { text: String },
    Cancelled,
    NoCode,
    CameraDenied,
    Failed,
}

impl From<Answer> for Scan {
    fn from(answer: Answer) -> Self {
        match answer {
            Answer::Text { text } => Self::Text(Zeroizing::new(text)),
            Answer::Cancelled => Self::Cancelled,
            Answer::NoCode => Self::NoCode,
            Answer::CameraDenied => Self::CameraDenied,
            Answer::Failed => Self::Failed,
        }
    }
}

/// Which sources this device reads a code from.
///
/// It is asked of the native half without waiting on the thread that asks: a native command arrives
/// on the application's main thread on Android, which a caller there must not hold.
pub async fn sources<R: Runtime>(app: &AppHandle<R>) -> Sources {
    #[cfg(mobile)]
    {
        use tauri::Manager as _;

        let platform = app.state::<crate::Platform<R>>();
        platform
            .call::<Sources>("scanSources", ())
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "the platform was not asked what it can scan");
                Sources::default()
            })
    }
    #[cfg(not(mobile))]
    {
        let _ = app;
        Sources::default()
    }
}

/// Shows the scanner and answers when it closes: with the code it read, or without one.
///
/// # Errors
///
/// Returns an error when the platform cannot show the scanner, or when this device has no scanner.
pub async fn camera<R: Runtime>(app: &AppHandle<R>) -> Result<Scan, PlatformError> {
    ask(app, "scanCamera").await
}

/// Shows the system's picker and answers with the code in the picture the person chose, or without
/// one.
///
/// # Errors
///
/// Returns an error when the platform cannot show the picker, or when this device has none.
pub async fn photo<R: Runtime>(app: &AppHandle<R>) -> Result<Scan, PlatformError> {
    ask(app, "scanPhoto").await
}

/// What the system says of this application's use of the camera.
///
/// A phone that cannot say is taken to be one that will ask, which is what offers the camera and
/// lets the system answer; a device with no camera permission to ask for (a desktop) has nothing to
/// refuse.
pub async fn camera_access<R: Runtime>(app: &AppHandle<R>) -> CameraAccess {
    #[cfg(mobile)]
    {
        use tauri::Manager as _;

        let platform = app.state::<crate::Platform<R>>();
        platform
            .call::<AccessAnswer>("cameraAccess", ())
            .await
            .map_or_else(
                |error| {
                    tracing::warn!(%error, "the platform was not asked about the camera");
                    CameraAccess::Prompt
                },
                |answer| answer.access,
            )
    }
    #[cfg(not(mobile))]
    {
        let _ = app;
        CameraAccess::Granted
    }
}

/// Opens this application's own page in the system's settings, where the camera is allowed.
///
/// # Errors
///
/// Returns an error when the platform cannot open it, or when there is no such page.
pub async fn open_settings<R: Runtime>(app: &AppHandle<R>) -> Result<(), PlatformError> {
    #[cfg(mobile)]
    {
        use tauri::Manager as _;

        let platform = app.state::<crate::Platform<R>>();
        let _: serde_json::Value = platform.call("openSettings", ()).await?;
        Ok(())
    }
    #[cfg(not(mobile))]
    {
        let _ = app;
        Err(PlatformError::new(
            "this device has no settings page to open",
        ))
    }
}

/// Keeps the screen on while `on` is true, which is while a value the person compares with another
/// device's shows, and lets it sleep again when it is false. A desktop has nothing to keep on.
///
/// # Errors
///
/// Returns an error when the platform cannot do it.
pub async fn keep_awake<R: Runtime>(app: &AppHandle<R>, on: bool) -> Result<(), PlatformError> {
    #[cfg(mobile)]
    {
        use tauri::Manager as _;

        #[derive(Serialize)]
        struct Awake {
            on: bool,
        }
        let platform = app.state::<crate::Platform<R>>();
        let _: serde_json::Value = platform.call("keepAwake", Awake { on }).await?;
        Ok(())
    }
    #[cfg(not(mobile))]
    {
        let _ = (app, on);
        Ok(())
    }
}

/// Moves the application to the background and leaves it running, which is what a Back does that no
/// open surface takes. Only Android asks for it: its Back key has no other end. Every other platform
/// does nothing: a desktop has nothing to leave, and the phone of Apple has no Back key and no native
/// half that could answer.
///
/// # Errors
///
/// Returns an error when the platform cannot do it.
pub async fn leave<R: Runtime>(app: &AppHandle<R>) -> Result<(), PlatformError> {
    #[cfg(target_os = "android")]
    {
        use tauri::Manager as _;

        let platform = app.state::<crate::Platform<R>>();
        let _: serde_json::Value = platform.call("leave", ()).await?;
        Ok(())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok(())
    }
}

#[cfg(mobile)]
async fn ask<R: Runtime>(app: &AppHandle<R>, method: &str) -> Result<Scan, PlatformError> {
    use tauri::Manager as _;

    let platform = app.state::<crate::Platform<R>>();
    let answer: Answer = platform.call(method, ()).await?;
    Ok(answer.into())
}

#[cfg(not(mobile))]
#[allow(clippy::unused_async)]
async fn ask<R: Runtime>(_app: &AppHandle<R>, _method: &str) -> Result<Scan, PlatformError> {
    Err(PlatformError::new("this device reads no QR code"))
}

/// Has `listener` called each time the application goes to the background, which is when what a
/// phone read and has not used must be let go of.
///
/// This is not the application's ceasing to be active: iOS also takes the application out of the
/// active state for the Control Center, the Notification Center and the system's own questions,
/// none of which takes it from the front, and a person who turns on Wi-Fi in the middle of pairing
/// has not left. The platform's half says when the application is in the background and nothing less.
///
/// The listener runs on the system's thread for the notification, so it starts any work of its own
/// on another. Only iOS needs this; Android's own signal (`onPause`) reaches the window's events.
///
/// # Errors
///
/// Returns an error when the native half cannot be asked to listen.
#[cfg(target_os = "ios")]
pub fn on_background<R: Runtime>(
    app: &AppHandle<R>,
    listener: impl Fn() + Send + Sync + 'static,
) -> Result<(), PlatformError> {
    use tauri::Manager as _;

    #[derive(serde::Serialize)]
    struct Watch {
        events: tauri::ipc::Channel<serde_json::Value>,
    }

    let events = tauri::ipc::Channel::<serde_json::Value>::new(move |_| {
        listener();
        Ok(())
    });
    let platform = app.state::<crate::Platform<R>>();
    let _: serde_json::Value = platform.call_blocking("watchBackground", Watch { events })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the native halves send is what this module reads: the five answers and nothing else.
    #[test]
    fn the_five_answers_the_native_halves_send_are_read() {
        let read = |text: &str| -> Scan {
            serde_json::from_str::<Answer>(text)
                .expect("an answer")
                .into()
        };
        assert_eq!(
            read(r#"{"outcome":"text","text":"abc"}"#),
            Scan::Text(Zeroizing::new("abc".to_owned()))
        );
        assert_eq!(read(r#"{"outcome":"cancelled"}"#), Scan::Cancelled);
        assert_eq!(read(r#"{"outcome":"no_code"}"#), Scan::NoCode);
        assert_eq!(read(r#"{"outcome":"camera_denied"}"#), Scan::CameraDenied);
        assert_eq!(read(r#"{"outcome":"failed"}"#), Scan::Failed);
        assert!(serde_json::from_str::<Answer>(r#"{"outcome":"text"}"#).is_err());
        assert!(serde_json::from_str::<Answer>(r#"{"outcome":"other"}"#).is_err());
    }

    /// What the native halves send about the camera is what this module reads.
    #[test]
    fn the_three_answers_about_the_camera_are_read() {
        let read = |text: &str| serde_json::from_str::<AccessAnswer>(text).map(|each| each.access);
        assert_eq!(
            read(r#"{"access":"granted"}"#).ok(),
            Some(CameraAccess::Granted)
        );
        assert_eq!(
            read(r#"{"access":"prompt"}"#).ok(),
            Some(CameraAccess::Prompt)
        );
        assert_eq!(
            read(r#"{"access":"denied"}"#).ok(),
            Some(CameraAccess::Denied)
        );
        assert!(read(r#"{"access":"other"}"#).is_err());
    }

    /// The text of a code holds an invitation's secret, so no way of printing a reading shows it.
    #[test]
    fn a_reading_never_prints_the_text_it_holds() {
        const SECRET: &str = "kr1.the-secret-in-a-code";
        let reading = Scan::Text(Zeroizing::new(SECRET.to_owned()));
        for printed in [format!("{reading:?}"), format!("{reading:#?}")] {
            assert!(!printed.contains(SECRET), "{printed}");
            assert!(printed.contains("Text"), "{printed}");
        }
        // The control: the other readings print, so the check is on what it was made to check.
        assert_eq!(format!("{:?}", Scan::NoCode), "NoCode");
    }
}
