//! The KalaReach companion application's native backend.
//!
//! The window is a WebView and the WebView is not trusted. Section 13 fixes the boundary: the
//! production front end is bundled, the WebView reaches the host only through named commands, and
//! no command is a general shell, a general filesystem path or a general protocol call. This crate
//! is that boundary, and the commands in [`commands`] are the whole of it.
//!
//! ```text
//!   WebView (bundled React)                native backend                 host
//!   ─────────────────────────   invoke     ──────────────────   kr-client  ────
//!   session_list            ────────────▶  Method::SessionList ──────────▶ session.list
//!   agent_prompt_submit     ────────────▶  Method::AgentPromptSubmit ────▶ agent.prompt.submit,
//!                                                                          on the session's worker,
//!                                                                          or through the host's
//!                                                                          daemon for a draft
//!   open_external           ────────────▶  scheme policy, then the platform opener
//!   …one command per operation, and nothing that names a method itself
//! ```
//!
//! # What keeps it a boundary
//!
//! Each command names exactly one [`kr_protocol::method::Method`] in its own body. The WebView
//! passes parameters; it never passes a method. A protocol operation the application does not use
//! has no command, so it cannot be reached from the page at all. [`commands::NAMED_COMMANDS`] is
//! that list as data, and the crate's tests hold the handler list and the allowlist to each other.

#[cfg(target_os = "macos")]
mod access_list;
pub mod account;
pub mod acquisition;
pub mod agent;
pub mod bound;
pub mod channel_messages;
pub mod commands;
pub mod connection;
pub mod contact;
pub mod device;
/// The checks a debug build runs on a phone for what the device keeps for itself.
#[cfg(debug_assertions)]
pub mod device_probe;
pub mod drafts;
pub mod error;
pub mod export;
pub mod fit;
pub mod hosts;
pub mod inbox;
pub mod launch;
pub mod lease;
pub mod link_item;
pub mod links;
pub mod machines;
pub mod mailbox;
pub mod open_transfers;
pub mod owner;
pub mod paired_drafts;
pub mod pairing;
pub mod places;
mod plugin_setup;
/// The checks a debug build runs for the voice call's bridge on a phone.
#[cfg(debug_assertions)]
pub mod probe;
pub mod push;
pub mod push_origin;
pub mod questions;
pub mod recovery;
pub mod remote;
pub mod retained;
pub mod revocation;
#[cfg(target_os = "ios")]
mod scene;
#[cfg(any(target_os = "ios", test))]
mod scene_role;
pub mod services;
pub mod session_images;
pub mod settings;
pub mod setup;
pub mod sharing;
pub mod standing;
pub mod state;
pub mod sync_service;
pub mod takeup;
pub mod target;
pub mod terminal;
#[cfg(feature = "testing")]
pub mod told;
pub mod transfers;
pub mod verify;
pub mod voice;
pub mod worker;

pub use error::{CommandError, Result};
pub use state::AppState;

use kr_protocol::error::ErrorCode;

/// Builds and runs the desktop application.
///
/// The window opens whether or not a host answers. A host that cannot be reached is a state the
/// interface has to have anyway, and starting into it is the honest thing to do: the person sees
/// the application, and the application says it is not in contact.
///
/// # Panics
///
/// Panics when the window cannot be created, which is not a condition the application can
/// continue past.
///
/// iOS and Android do not run a binary of their own: the system starts the process and calls
/// into this library. `mobile` is where that call arrives.
pub fn run() {
    use tauri::Manager as _;

    let builder = tauri::Builder::default()
        // The page holds no permission for the pasteboard: native code reads an invitation there
        // itself, so its text never reaches the page.
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(companion_platform::init())
        .manage(AppState::new())
        // The links to each session's own worker, which the agent's calls travel on.
        .manage(agent::WorkerLinks::local())
        .invoke_handler(commands::handlers());
    // The raw terminal views, and the rule that ends a page's views when it loads again.
    terminal::install(builder, terminal::TerminalViews::local())
        .setup(|app| {
            // A simulator launch can ask to start with the device locked, before anything reads the
            // secure store.
            #[cfg(all(debug_assertions, target_os = "ios"))]
            companion_platform::protection::model::arm_from_environment();
            // The place for what this application keeps on this device: the answers a host did not
            // confirm and the drafts a person has not sent. It is given before the window opens, so
            // no command the page calls at once finds the application without it.
            match app.path().app_data_dir() {
                Ok(data) => app.state::<AppState>().keep_under(&data),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "no application data directory, so no answer and no draft can be kept"
                    );
                }
            }
            // The one task that tells the page each change of the connection, in order, before any
            // choice of host can make one.
            contact::serve(app.handle());
            open_main_window(app.handle())?;
            // A debug build on a phone reads the request a probe left. A run of a whole call
            // names the voice service and the account it uses, and they are managed here, before
            // the application's own: a state is managed once, and the first one stays.
            #[cfg(all(debug_assertions, mobile))]
            let probe = probe::take(app.handle());
            #[cfg(all(debug_assertions, mobile))]
            if let Some(harness) = probe.as_ref().and_then(probe::Request::harness) {
                manage_harness(app.handle(), harness)?;
            }
            app.manage(account::AccountSlot::new(account_builder(
                app.handle().clone(),
            )));
            // A computer with a host of its own reaches that one. A phone has none, and takes up
            // the paired host it was last told to use, once its pairing records are open below.
            #[cfg(desktop)]
            {
                let _ = connection::reach_host_on_this_machine(
                    app.handle(),
                    connection::this_machines_host,
                );
            }
            // The account is built off the thread the platform starts the application on, so the
            // window does not wait for it. The pairing records are opened below on this thread,
            // because a phone's host list needs them at once; the secure store answers there, since
            // the native half is called on a queue of its own and not on this thread.
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Err(error) = handle.state::<account::AccountSlot>().get().await {
                    tracing::warn!(%error, "the account is not available on this device");
                }
            });
            app.manage(voice_calls(app.handle()));
            watch_drops(app.handle());
            #[cfg(mobile)]
            watch_suspension(app.handle());
            open_sync_service(app.handle());
            open_pairing(app.handle());
            #[cfg(all(debug_assertions, mobile))]
            if let Some(request) = probe {
                probe::start(app.handle(), request);
            }
            #[cfg(all(debug_assertions, mobile))]
            device_probe::start(app.handle());
            // A device run of notifications leaves its own request, which names a gateway in place
            // of the managed service's and may name a token in place of the platform's.
            #[cfg(all(debug_assertions, mobile))]
            if let Some(request) = probe::notifications::take(app.handle()) {
                probe::notifications::start(app.handle(), request);
            }
            Ok(())
        })
        .build(context())
        .expect("the companion window could not be created")
        .run(|app, event| {
            #[cfg(target_os = "ios")]
            scene::on_run_event(app, &event);
            #[cfg(not(target_os = "ios"))]
            let _ = (app, event);
        });
}

/// The application's context: its configuration, its capabilities and the front end it embeds.
///
/// The framework's macro reads them when this library compiles, and writes the files it embeds into
/// the build script's output directory as it does, directly and not through a rename. The library's
/// unit tests start no window, so their build leaves the macro out: with it, two compiles of this
/// crate would write and read the same files at once, and a compile can embed part of a file.
#[cfg(not(test))]
fn context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

/// No unit test starts the application, so none asks for its context.
#[cfg(test)]
fn context() -> tauri::Context<tauri::Wry> {
    unreachable!("the library's unit tests start no window")
}

/// The entry point the phone's own runtime calls.
///
/// A desktop build runs a binary whose `main` calls [`run`]. iOS and Android start the process
/// themselves and call a C entry point instead, which the framework's macro writes beside the
/// function it is put on. That generated item carries no documentation of its own and there is
/// nowhere to put any, so the rule is relaxed for this module and for nothing else.
#[cfg(mobile)]
pub mod mobile {
    #![allow(
        missing_docs,
        reason = "the platform's entry point is written by the framework's macro"
    )]

    /// Starts the application on a phone.
    ///
    /// The same `run` the desktop window uses. There is no second application here: a phone and a
    /// desktop differ in how the process begins, and in nothing after that.
    #[tauri::mobile_entry_point]
    pub fn start() {
        super::run();
    }
}

/// Opens the main window from its configuration, with the navigation guard.
///
/// The window's settings stay in `tauri.conf.json`, which marks it not to be created by itself, so
/// it is built here with handlers that keep it on the bundled interface.
fn open_main_window(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::Manager as _;

    let configuration = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == "main")
        .cloned()
        .expect("the configuration describes the main window");
    let development = if tauri::is_dev() {
        app.config().build.dev_url.clone()
    } else {
        None
    };
    // The person's settings are in the window's document before the page's first script runs, so
    // the colour mode is applied before the first paint.
    let settings = app
        .state::<AppState>()
        .settings()
        .map(|settings| settings.local().initial_script())
        .unwrap_or_default();
    account::navigation::guard(
        tauri::WebviewWindowBuilder::from_config(app, &configuration)?
            .initialization_script(settings),
        development,
    )
    .build()?;
    Ok(())
}

/// The voice calls of this application: a phone's own through native code, and none on a desktop,
/// which negotiates no media connection.
#[cfg(mobile)]
fn voice_calls(app: &tauri::AppHandle) -> voice::Calls {
    use std::sync::Arc;

    use companion_platform::call::{NativeCalls, PluginCommands};
    use tauri::Manager as _;

    match voice::Service::managed() {
        Ok(service) => {
            let calls = voice::Calls::on_phone(
                Arc::new(NativeCalls::new(PluginCommands::new(app.clone()))),
                verify::pairing_ceremony(app),
                service,
                voice::Timings::default(),
                // What a call left owed, and the note, are kept in the application's own directory.
                match app.path().app_data_dir() {
                    Ok(directory) => voice::Kept::at(directory),
                    Err(error) => {
                        tracing::warn!(%error, "this device has no place to keep what a voice call left owed");
                        voice::Kept::nowhere()
                    }
                },
            );
            calls.know_pairings(hosts::pairing_known(app.clone()));
            calls
        }
        Err(error) => {
            tracing::warn!(%error, "this device cannot reach the voice service, so it holds no call");
            voice::Calls::absent()
        }
    }
}

#[cfg(desktop)]
fn voice_calls(_app: &tauri::AppHandle) -> voice::Calls {
    voice::Calls::absent()
}

/// Gives a run of a whole call on a phone the voice service and the account it names, and calls
/// made through native code at that service.
#[cfg(all(debug_assertions, mobile))]
fn manage_harness(
    app: &tauri::AppHandle,
    harness: &probe::harness::Harness,
) -> std::result::Result<(), String> {
    use std::sync::Arc;

    use companion_platform::call::{NativeCalls, PluginCommands};
    use tauri::Manager as _;

    let kept = match app.path().app_data_dir() {
        Ok(directory) => voice::Kept::at(directory),
        Err(_) => voice::Kept::nowhere(),
    };
    app.manage(harness.account());
    app.manage(voice::Calls::on_phone(
        Arc::new(NativeCalls::new(PluginCommands::new(app.clone()))),
        verify::pairing_ceremony(app),
        harness.service()?,
        voice::Timings::default(),
        kept,
    ));
    Ok(())
}

/// Builds the account: the managed service on its fixed origin, the device's secure store, and
/// the carrier this platform signs in through.
fn account_builder(app: tauri::AppHandle) -> account::Build {
    Box::new(move || {
        let app = app.clone();
        Box::pin(async move { build_account(&app) })
    })
}

fn build_account(
    app: &tauri::AppHandle,
) -> std::result::Result<std::sync::Arc<account::Account>, String> {
    use std::sync::Arc;

    use kr_client::services::account::deletion::ManagedAccountDeletion;
    use kr_client::services::account::{
        ACCOUNT_ORIGIN, AccountHttp, AccountService, Client, ManagedAccountService, SignedInAccount,
    };
    use kr_client::services::{HttpDeadlines, HttpService, ServiceHttp, managed_response_limits};
    use tauri::Emitter as _;

    // A launch that counts or clears the keychain's groups settles nothing the account left there.
    #[cfg(all(debug_assertions, target_os = "ios"))]
    if device_probe::leaves_the_keychain_alone() {
        return Err("this launch only looks at the keychain".to_owned());
    }
    let client = if cfg!(mobile) {
        Client::Mobile
    } else {
        Client::Desktop
    };
    let origin = kr_protocol::service::GatewayOrigin::new(ACCOUNT_ORIGIN)
        .map_err(|error| error.to_string())?;
    let http = HttpService::with(
        origin.clone(),
        HttpDeadlines::default(),
        managed_response_limits(),
    )
    .map_err(|error| error.to_string())?;
    let http = Arc::new(http);
    let managed = Arc::new(ManagedAccountService::new(
        Arc::clone(&http) as Arc<dyn AccountHttp>
    ));
    let service: Arc<dyn AccountService> = Arc::clone(&managed) as Arc<dyn AccountService>;
    let store = companion_platform::secrets::open(app).map_err(|error| error.to_string())?;
    // A queue an earlier release kept names no client: its requests went out as the client that
    // release was. That client need not stay the client of a request, though today the two are the
    // same value, so it has an expression of its own and does not follow `client`.
    let client_of_old_entries = if cfg!(mobile) {
        Client::Mobile
    } else {
        Client::Desktop
    };
    #[allow(unused_mut, reason = "a desktop also locks across processes")]
    let mut signed_in = SignedInAccount::new(Arc::clone(&service), store, client)
        .with_client_of_old_entries(client_of_old_entries);
    #[cfg(desktop)]
    {
        use tauri::Manager as _;
        let directory = app
            .path()
            .app_data_dir()
            .map_err(|error| error.to_string())?;
        std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        signed_in = signed_in.with_shared_lock(directory.join("account.lock"));
    }
    #[cfg(desktop)]
    let carrier: Arc<dyn account::carrier::Carrier> = Arc::new(account::carrier::Loopback::new(
        Arc::new(account::carrier::SystemBrowser(app.clone())),
    ));
    #[cfg(mobile)]
    let carrier: Arc<dyn account::carrier::Carrier> =
        Arc::new(account::carrier::Session::new(app.clone()));
    let emitter = app.clone();
    let signed_in = Arc::new(signed_in);
    #[allow(
        unused_mut,
        reason = "a desktop also holds the deletion across processes"
    )]
    let mut deletion = ManagedAccountDeletion::new(
        &origin,
        http as Arc<dyn ServiceHttp>,
        Arc::clone(&signed_in),
    );
    #[cfg(desktop)]
    {
        use tauri::Manager as _;
        let directory = app
            .path()
            .app_data_dir()
            .map_err(|error| error.to_string())?;
        deletion = deletion.with_shared_lock(directory.join("deletion.lock"));
    }
    let deletion = Arc::new(deletion);
    Ok(Arc::new(account::Account::new(
        signed_in,
        service,
        origin,
        carrier,
        Arc::new(move |view| {
            let _ = emitter.emit(account::ACCOUNT_EVENT, view);
        }),
        deletion,
        managed as Arc<dyn machines::Offering>,
    )))
}

/// Lets go of what a phone read and has not used when the application stops being in front: the
/// invitation held for the person, and an intake that waits for the answer to the alert. When the
/// application comes back to the front the release matrix is read if the copy is due. The events
/// are the platform's (`onPause` and `onResume` on Android, the first `onResume` ignored); nothing
/// in the page can produce them.
#[cfg(target_os = "android")]
fn watch_suspension(app: &tauri::AppHandle) {
    use tauri::Manager as _;

    let handle = app.clone();
    let watching = companion_platform::scan::on_background(app, move || {
        handle.state::<AppState>().background();
    });
    app.state::<AppState>().plugin_setup.watch(watching.is_ok());
    if let Err(error) = watching {
        tracing::warn!(%error, "cannot detect background entry, so setup is unavailable");
    }

    for (_, window) in app.webview_windows() {
        let handle = app.clone();
        window.on_window_event(move |event| match event {
            tauri::WindowEvent::Suspended => {
                launch::pause_shortcuts(&handle);
                if let Ok(device) = handle.state::<AppState>().device() {
                    device.suspend();
                }
            }
            tauri::WindowEvent::Resumed => {
                if let Ok(device) = handle.state::<AppState>().device() {
                    device.resumed();
                }
            }
            _ => {}
        });
    }
}

/// The same on iOS, where the window's `Suspended` event is raised when the scene resigns active,
/// which iOS also does for the Control Center, the Notification Center and the system's own
/// questions: a person who turns on Wi-Fi in the middle of pairing has not left, and the invitation
/// they scanned stays. The platform plugin says when the application goes to the background.
#[cfg(target_os = "ios")]
fn watch_suspension(app: &tauri::AppHandle) {
    use tauri::Manager as _;

    let handle = app.clone();
    let watching = companion_platform::scan::on_background(app, move || {
        // A debug build says so on its error stream, for a device run that shows the entry into
        // the background still reaches the device after the window was made again.
        #[cfg(debug_assertions)]
        eprintln!("KalaReach scene probe (rust): the background entry reached the device");
        launch::pause_shortcuts(&handle);
        handle.state::<AppState>().background();
        if let Ok(device) = handle.state::<AppState>().device() {
            device.suspend();
        }
    });
    app.state::<AppState>().plugin_setup.watch(watching.is_ok());
    if let Err(error) = watching {
        tracing::warn!(%error, "cannot detect background entry, so setup is unavailable");
    }
}

/// Records what the platform drops on this window, and tells the interface about it.
///
/// The bytes never reach the page: the platform gives this process a path, the backend remembers
/// it, and the page is told the name so it can show what was dropped. An upload spends one of
/// these, and a path the page names on its own was never dropped.
///
/// This reads the window's own event rather than the application's event bus. The bus carries an
/// event of the same name to the page, and the page can emit on it: a backend that took its
/// authority from the bus would let the page name any file it liked and have it read. The
/// window's callback comes from the platform and nothing in the page can produce it.
fn watch_drops(app: &tauri::AppHandle) {
    use tauri::{Emitter as _, Manager as _};

    for (_, window) in app.webview_windows() {
        let handle = app.clone();
        window.on_window_event(move |event| {
            let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = event
            else {
                return;
            };
            if paths.is_empty() {
                return;
            }
            handle.state::<AppState>().dropped(paths.clone());
            let named: Vec<String> = paths
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect();
            let _ = handle.emit(DROPPED_EVENT, named);
        });
    }
}

/// Opens this computer as a device that pairs, and as an owner device of the hosts it owns, on
/// this computer's own parts, ceremony and pasteboard, and starts telling the page about both,
/// and then starts what needs the pairing records.
///
/// A computer whose keys or records cannot be opened still runs: the pairing commands say why
/// they cannot, in words the page shows where the pairing screen would be, and everything else
/// works as it did. A phone that was started before its first unlock cannot open them yet, and
/// opens them in place when the device may have been unlocked ([`open_after_unlock`]).
fn open_pairing(app: &tauri::AppHandle) {
    // A launch that counts or clears the keychain's groups finds them as they were, so it makes
    // none of the keys the records hold.
    #[cfg(all(debug_assertions, target_os = "ios"))]
    if device_probe::leaves_the_keychain_alone() {
        return;
    }
    // The system is listened to before the first try, so an unlock that falls between the try and
    // the wait is heard.
    #[cfg(target_os = "ios")]
    watch_for_unlock(app);
    if matches!(open_records(app), Opening::Opened) {
        start_with_records(app);
    }
}

/// What one try at opening the pairing records came to.
enum Opening {
    /// This try opened them.
    Opened,
    /// They were open already, and the try did nothing.
    AlreadyOpen,
    /// They are still not open, and the reason is recorded.
    Failed,
}

/// Tries to open the pairing records, unless they are open, one try at a time.
///
/// A try that fails records why, and says the device is locked when the system says so: the
/// records are then opened again at the next unlock.
fn open_records(app: &tauri::AppHandle) -> Opening {
    use tauri::Manager as _;

    let state = app.state::<AppState>();
    let _turn = state.opening_records();
    if state.records_are_open() {
        return Opening::AlreadyOpen;
    }
    match open_the_records(app) {
        Ok(()) => Opening::Opened,
        Err(error) => {
            tracing::warn!(%error, "this computer's pairing records could not be opened");
            state.records_not_opened(if companion_platform::protection::is_available(app) {
                state::RecordsNotOpen::Failed(error.message)
            } else {
                state::RecordsNotOpen::Locked
            });
            Opening::Failed
        }
    }
}

/// Has the pairing records opened again each time the device may have been unlocked, until they
/// are open.
#[cfg(target_os = "ios")]
fn watch_for_unlock(app: &tauri::AppHandle) {
    let handle = app.clone();
    let watching = companion_platform::protection::on_unlock(app, move || {
        // The system calls this on its own thread, which must not wait for the native half.
        let handle = handle.clone();
        tauri::async_runtime::spawn_blocking(move || open_after_unlock(&handle));
    });
    if let Err(error) = watching {
        tracing::warn!(%error, "the device's unlock cannot be heard, so the pairing records open at the next start");
    }
}

/// Opens the pairing records at an unlock, or when the application comes to the foreground, when a
/// start before it could not, starts what needs them, and then tells the page, so that what the page
/// asks for next is there. A try that fails tells the page the words that now stand where the
/// pairing screen would be: the device is no longer locked, and the cause is another.
///
/// When the records are open already, the call is an unlock or an entry into the foreground, and
/// the device reads the release matrix if its copy is due. This is the one call that platform makes
/// at every entry into the foreground, which the window's own events are not known to survive on
/// iOS.
#[cfg(target_os = "ios")]
fn open_after_unlock(app: &tauri::AppHandle) {
    use tauri::Manager as _;

    match open_records(app) {
        Opening::Opened => {
            start_with_records(app);
            tell_the_page_the_records_are_open(app);
        }
        Opening::Failed => tell_the_page_the_records_are_not_open(app),
        Opening::AlreadyOpen => {
            if let Ok(device) = app.state::<AppState>().device() {
                device.resumed();
            }
        }
    }
}

/// Tells the page, which read the records as not open for one reason, the words for the reason
/// that stands now.
#[cfg(target_os = "ios")]
fn tell_the_page_the_records_are_not_open(app: &tauri::AppHandle) {
    use tauri::{Emitter as _, Manager as _};

    if let Err(error) = app.state::<AppState>().device() {
        let _ = app.emit(
            pairing::PAIRING_EVENT,
            pairing::PairingUnavailable {
                unavailable: error.message,
            },
        );
    }
}

/// Tells the page, which read the records as not open, what it would have read had they been.
#[cfg(target_os = "ios")]
fn tell_the_page_the_records_are_open(app: &tauri::AppHandle) {
    use tauri::{Emitter as _, Manager as _};

    let state = app.state::<AppState>();
    if let Ok(device) = state.device() {
        publish_the_pairing_view(app, &device);
    }
    if let Ok(owner) = state.owner() {
        let _ = app.emit(pairing::CONFIRMATIONS_EVENT, owner.view());
    }
    // The notifications desk opens with the records, after the page asked for it and was told
    // there was none.
    if let Some(desk) = state.push() {
        let _ = app.emit(push::PUSH_EVENT, desk.view());
    }
}

/// Whether the open of the pairing records wakes the decision. The start's first change of the
/// pairing's sources wakes it once on every platform. A phone is woken at the open too. A computer is
/// woken at the open only where the choice could not be read: with no connection every local command
/// would be refused. A failed decision is tried again by itself.
#[must_use]
pub fn decides_at_the_open(state: &AppState) -> bool {
    cfg!(mobile)
        || state
            .device()
            .is_ok_and(|device| device.host_in_use().is_err())
}

/// Starts what needs the pairing records: on a phone the decision that takes up the host its
/// commands last went to, or a pairing that is owed, and recovery and settings sync, which need
/// this computer's keys.
fn start_with_records(app: &tauri::AppHandle) {
    use tauri::Manager as _;

    let state = app.state::<AppState>();
    if decides_at_the_open(&state) {
        state.takeup().wake();
    }
    open_recovery(app);
    open_mailbox(app);
    #[cfg(mobile)]
    open_push(app);
    settle_deleted_account(app);
}

/// Looks after a deletion an earlier run left, now that the notifications and the recovery record
/// its steps settle are open: a confirmation without an answer is asked about, and what a closed
/// account left to settle on this device is settled.
fn settle_deleted_account(app: &tauri::AppHandle) {
    use tauri::Manager as _;

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let slot = app.state::<account::AccountSlot>();
        let Ok(account) = slot.get().await else {
            return;
        };
        account::deletion::resume(&app.state::<AppState>(), account).await;
    });
}

fn open_the_records(app: &tauri::AppHandle) -> Result<()> {
    use std::sync::Arc;

    use tauri::Manager as _;

    let data = app.path().app_data_dir().map_err(|error| {
        error::CommandError::stated(
            ErrorCode::ResourceUnavailable,
            format!("there is no application data directory: {error}"),
        )
    })?;
    keep_records_out_of_backup(app, &data)?;
    // The application's one secure store, as the account opens it: on a phone the native one,
    // which the keyring the host's own store goes through does not reach.
    let secrets = companion_platform::secrets::open(app).map_err(|error| {
        error::CommandError::stated(
            ErrorCode::ResourceUnavailable,
            format!("the secret store could not be opened: {error}"),
        )
    })?;
    // The name is asked of the phone's native half, which waits here, as the secure store does.
    let name = device::this_computer(app);
    let mut parts = device::Parts::platform(secrets, name, application_clock(app)?)?;
    parts.leases = Some(lease::LeaseDesk::for_app(app));
    start_pairing(
        app,
        &data,
        parts,
        verify::pairing_ceremony(app),
        verify::platform_ceremony(app.get_webview_window("main")),
        Arc::new(pairing::NativeIntake::new(app.clone())),
    )
}

/// The clock this computer's pairing attempts are measured on.
///
/// The Apple mobile systems name no boot to an application, so a phone keeps the small record its
/// clock reads the boot from beside the application's caches (see
/// [`kr_client::pairing::clock`]). Every other system's kernel names its boot.
#[cfg(all(target_vendor = "apple", not(target_os = "macos")))]
fn application_clock(app: &tauri::AppHandle) -> Result<kr_client::pairing::clock::DeviceClock> {
    use tauri::Manager as _;

    let caches = app.path().app_cache_dir().map_err(|error| {
        error::CommandError::stated(
            ErrorCode::ResourceUnavailable,
            format!("there is no application cache directory: {error}"),
        )
    })?;
    kr_client::pairing::clock::DeviceClock::resumed(&caches.join("pairing-boot")).map_err(|error| {
        error::CommandError::stated(
            ErrorCode::ResourceUnavailable,
            format!("this device's boot could not be recorded: {error}"),
        )
    })
}

#[cfg(not(all(target_vendor = "apple", not(target_os = "macos"))))]
fn application_clock(_app: &tauri::AppHandle) -> Result<kr_client::pairing::clock::DeviceClock> {
    kr_client::pairing::clock::DeviceClock::current().map_err(error::CommandError::from)
}

/// Makes `directory` and marks it as not to be backed up, so that nothing written in it afterwards
/// is.
///
/// What it keeps means something only beside this device's keychain keys, and those keys stay on
/// this device: a backup restored onto another phone would bring the records without the keys.
#[cfg(target_os = "ios")]
fn keep_out_of_backup<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    directory: &std::path::Path,
) -> Result<()> {
    let unavailable = |what: &str, error: &dyn std::fmt::Display| {
        error::CommandError::stated(
            ErrorCode::ResourceUnavailable,
            format!("{} could not be {what}: {error}", directory.display()),
        )
    };
    kr_ipc::paths::create_private_directory(directory)
        .map_err(|error| unavailable("made", &error))?;
    companion_platform::backup::keep_out(app, directory)
        .map_err(|error| unavailable("kept out of the backup", &error))
}

/// Marks the directories of the pairing records as not to be backed up, before they are opened.
///
/// A backup restored onto another phone would bring the records without the keys, and the attempt
/// budget would then refuse every code. With no records restored the person pairs again.
#[cfg(target_os = "ios")]
fn keep_records_out_of_backup(app: &tauri::AppHandle, data: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;

    // A new installation has no data directory yet: the system names it and does not make it. It
    // is made here, owner-only with any parent it is missing, as the attempt budget makes its own
    // path; the records' directories are made inside it.
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(data)
        .map_err(|error| {
            error::CommandError::stated(
                ErrorCode::ResourceUnavailable,
                format!("{} could not be made: {error}", data.display()),
            )
        })?;
    for name in [device::HOSTS_DIRECTORY, device::BUDGET_DIRECTORY] {
        keep_out_of_backup(app, &data.join(name))?;
    }
    Ok(())
}

#[cfg(not(target_os = "ios"))]
const fn keep_records_out_of_backup(
    _app: &tauri::AppHandle,
    _data: &std::path::Path,
) -> Result<()> {
    Ok(())
}

/// Makes the folder the copy of the release matrix is kept in, before the device that reads the
/// matrix opens. It never stops the device from opening: with no folder the device finds no copy
/// and keeps what a read accepts in memory only.
///
/// On a phone the folder is kept out of the backup, as the pairing records' folders are. A folder
/// that cannot be marked is purged and removed, since a copy in it may have come from a backup, and
/// the matrix is read again at the next start. When even the removal fails the folder is left, and
/// the reader keeps its copy there.
#[cfg(target_os = "ios")]
fn prepare_the_copy_folder<R: tauri::Runtime>(app: &tauri::AppHandle<R>, data: &std::path::Path) {
    let folder = data.join(device::RELEASE_MATRIX_DIRECTORY);
    if let Err(error) = keep_out_of_backup(app, &folder) {
        tracing::warn!(%error, "no copy of the release matrix is kept, because its folder cannot be kept out of the backup");
        if let Err(error) = std::fs::remove_dir_all(&folder)
            && folder.exists()
        {
            tracing::warn!(%error, "the folder of the copy of the release matrix cannot be removed");
        }
    }
}

/// The same on every other system, where the folder is only made.
#[cfg(not(target_os = "ios"))]
fn prepare_the_copy_folder<R: tauri::Runtime>(_app: &tauri::AppHandle<R>, data: &std::path::Path) {
    if let Err(error) = std::fs::create_dir_all(data.join(device::RELEASE_MATRIX_DIRECTORY)) {
        tracing::warn!(%error, "no copy of the release matrix is kept, because its folder cannot be made");
    }
}

/// Opens the sync service setting, which needs no keys, and starts telling the page about the
/// settings, so a step that begins at once is heard.
fn open_sync_service(app: &tauri::AppHandle) {
    use tauri::Manager as _;

    let Ok(data) = app.path().app_data_dir() else {
        tracing::warn!("no application data directory, so this computer keeps no sync setting");
        return;
    };
    start_sync_service(app, &data);
    watch_settings(app);
}

/// Opens recovery and lets this computer take part in settings sync, on this computer's own keys.
/// They are started when the pairing records are open, since the keys are opened with them.
fn open_recovery(app: &tauri::AppHandle) {
    use tauri::Manager as _;

    let Ok(data) = app.path().app_data_dir() else {
        return;
    };
    let Ok(device) = app.state::<AppState>().device() else {
        return;
    };
    if let Err(error) = start_recovery(app, &data, device.identity()) {
        tracing::warn!(%error, "this computer's recovery records could not be opened");
    }
    let hosts = std::sync::Arc::new(settings::connected::ConnectedHosts::new(app.clone()));
    let ceremony = verify::platform_ceremony(app.get_webview_window("main"));
    match start_settings_sync(app, device.identity(), hosts, ceremony) {
        Ok(()) => keep_settings_in_step(app),
        Err(error) => {
            tracing::warn!(%error, "this computer cannot take part in settings sync");
        }
    }
    if let Err(error) = start_settings_saving(app) {
        tracing::warn!(%error, "this computer cannot save its settings with its recovery bundle");
    }
}

/// Opens this computer's reader of its own mailbox, once the pairing records and the sync service
/// setting are open.
fn open_mailbox(app: &tauri::AppHandle) {
    use tauri::Manager as _;

    let Ok(data) = app.path().app_data_dir() else {
        return;
    };
    if let Err(error) = start_mailbox(app, &data) {
        tracing::warn!(%error, "this computer's reader of its mailbox could not be opened");
    }
}

/// Tells the page, on [`settings::SETTINGS_EVENT`], whenever what it shows of the settings changes.
pub fn watch_settings<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::{Emitter as _, Manager as _};

    let Ok(settings) = app.state::<AppState>().settings() else {
        return;
    };
    let handle = app.clone();
    settings.told().by(move || {
        if let Ok(settings) = handle.state::<AppState>().settings() {
            let view = settings.view();
            #[cfg(feature = "testing")]
            told::tap(&handle, settings::SETTINGS_EVENT, &view);
            let _ = handle.emit(settings::SETTINGS_EVENT, view);
        }
    });
}

/// Lets this computer take part in settings sync, on `identity`'s keys and secure store and the
/// sync service the setting names, with its records under the data directory the settings were
/// opened with. The drafts of this computer's draft desk travel in the same collection when the
/// person turns that on, `hosts` says what this computer can read of each host's privacy mode and
/// which devices each lists, and `ceremony` is what adding a device to the settings and joining
/// them ask the person to complete.
///
/// # Errors
///
/// Returns a local failure when the settings or the sync service setting were not opened first, or
/// sync's directory cannot be made.
pub fn start_settings_sync<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    identity: &device::DeviceIdentity,
    hosts: std::sync::Arc<dyn settings::Hosts>,
    ceremony: std::sync::Arc<dyn kr_client::pairing::owner::Ceremony>,
) -> Result<()> {
    use std::sync::Arc;

    use tauri::Manager as _;

    let state = app.state::<AppState>();
    state.settings()?.take_part(
        settings::SyncParts {
            keys: identity.keys.clone(),
            secrets: Arc::clone(&identity.secrets),
            service: state.sync_service()?,
            clients: state.sync_clients(identity),
        },
        state.drafts(),
        hosts,
        ceremony,
    )
}

/// How long settings sync waits between looking for what another device changed.
const SETTINGS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// How long a change to the drafts is let settle before a pass takes it up, so that a person typing
/// is one pass and not one for every pause.
const DRAFTS_SETTLE: std::time::Duration = std::time::Duration::from_secs(5);

/// Starts the task that brings this computer and the sync service to the same settings now, every
/// [`SETTINGS_INTERVAL`] after, and shortly after a draft is saved or removed. Nothing is sent
/// while settings sync is off.
fn keep_settings_in_step(app: &tauri::AppHandle) {
    use tauri::Manager as _;

    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let Ok(settings) = handle.state::<AppState>().settings() else {
                tokio::time::sleep(SETTINGS_INTERVAL).await;
                continue;
            };
            let _ = settings.sync_quietly().await;
            tokio::select! {
                () = tokio::time::sleep(SETTINGS_INTERVAL) => {}
                () = settings.drafts_changed() => tokio::time::sleep(DRAFTS_SETTLE).await,
            }
        }
    });
}

/// Opens the sync service setting kept under `data`.
pub fn start_sync_service<R: tauri::Runtime>(app: &tauri::AppHandle<R>, data: &std::path::Path) {
    use tauri::Manager as _;

    app.state::<AppState>()
        .sync_service_opened(std::sync::Arc::new(sync_service::SyncService::open(data)));
}

/// Opens recovery over the records kept under `data`, with the seed in `identity`'s secret store
/// and `identity`'s authorisation key signing for the service each step reaches: the one a record
/// names, and for a record not yet made, the one the sync service setting names.
///
/// # Errors
///
/// Returns a local failure when the setting was not opened first or recovery's directory cannot
/// be made.
pub fn start_recovery<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    data: &std::path::Path,
    identity: &device::DeviceIdentity,
) -> Result<()> {
    use std::sync::Arc;

    use tauri::Manager as _;

    // Recovery's records name a bundle whose seed is in this device's keychain, so a restore onto
    // another phone must not bring them. The directory is marked before it is opened, and a fault
    // here stays with recovery.
    #[cfg(target_os = "ios")]
    keep_out_of_backup(app, &data.join(recovery::DIRECTORY))?;
    let state = app.state::<AppState>();
    let recovery = recovery::Recovery::open(
        data,
        Arc::clone(&identity.secrets),
        identity.keys.authorisation.clone(),
        state.sync_service()?,
        state.sync_clients(identity),
    )?;
    state.recovery_opened(Arc::new(recovery));
    Ok(())
}

/// Starts saving this computer's settings with the recovery bundle: a step runs now, after a change
/// to the settings once they have been quiet, after a recovery step that reached the service,
/// after a turn-on that left a write outstanding or a removal whose answer was lost, and at the
/// end of the window after a step that failed. The settings and recovery are opened first.
/// The settings the bundle holds are listed and removed through the retained flow from here on.
/// The oldest level this release retains decides whether a member is written: while it is below the
/// first level that reads one, nothing is (see [`recovery::SETTINGS_READ_FROM`]).
///
/// # Errors
///
/// Returns a local failure when the settings or recovery were not opened.
pub fn start_settings_saving<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Result<()> {
    start_saving(app, recovery::oldest_retained_level())
}

/// As [`start_settings_saving`], for a release whose oldest retained level is `oldest_retained`:
/// a case runs both sides of the writer's level.
///
/// # Errors
///
/// Returns a local failure when the settings or recovery were not opened.
#[cfg(feature = "testing")]
pub fn start_settings_saving_at<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    oldest_retained: kr_protocol::update::CompatibilityLevel,
) -> Result<()> {
    start_saving(app, oldest_retained)
}

fn start_saving<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    oldest_retained: kr_protocol::update::CompatibilityLevel,
) -> Result<()> {
    use std::sync::Arc;

    use tauri::Manager as _;

    let state = app.state::<AppState>();
    let settings = state.settings()?;
    let recovery = state.recovery()?;
    recovery.save_settings_from(
        Arc::clone(&settings) as Arc<dyn recovery::SettingsSource>,
        oldest_retained,
    );
    state
        .retained()
        .saved_settings_from(Arc::new(retained::NativeSavedSettings::new(app.clone())));
    let changed = Arc::clone(&recovery);
    settings
        .local()
        .changed()
        .by(move || changed.settings_changed());
    let emitter = app.clone();
    recovery.told().by(move || {
        use tauri::Emitter as _;

        #[cfg(feature = "testing")]
        told::tap(&emitter, recovery::RECOVERY_EVENT, &());
        let _ = emitter.emit(recovery::RECOVERY_EVENT, ());
    });
    recovery.settings_wanted();
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        recovery
            .keep_settings_saved(|| {
                let handle = handle.clone();
                async move {
                    match handle.try_state::<account::AccountSlot>() {
                        Some(slot) => slot.get().await.cloned(),
                        None => Err(CommandError::local_failure(
                            "this computer's account could not be opened",
                        )),
                    }
                }
            })
            .await;
    });
    Ok(())
}

/// Opens this phone's notifications, with their record under `data`, over the pairing records.
#[cfg(mobile)]
fn open_push(app: &tauri::AppHandle) {
    use tauri::Manager as _;

    let Ok(data) = app.path().app_data_dir() else {
        return;
    };
    if let Err(error) = start_push(app, &data) {
        tracing::warn!(%error, "this phone's notifications could not be opened");
    }
}

/// Opens this phone's notifications over the record kept under `data`: the platform plugin is the
/// native half, the paired connection is the way to a host, and the page is told on
/// [`push::PUSH_EVENT`] whenever where they stand changes.
///
/// # Errors
///
/// Returns a local failure when the pairing records are not open, or when the push gateway origin
/// this build was given is not one (the build step refuses such a value, so only a library built
/// around it reaches this).
pub fn start_push<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    data: &std::path::Path,
) -> Result<()> {
    use std::sync::Arc;

    use tauri::{Emitter as _, Manager as _};

    let state = app.state::<AppState>();
    let device = state.device()?;
    let emitter = app.clone();
    let desk = push::PushDesk::open(
        data,
        Arc::clone(&device),
        Arc::new(push::PluginNative(app.clone())),
        Arc::new(push::ConnectionRegistrar::new(device)),
        push::Wiring::product()?,
        move |view| {
            let _ = emitter.emit(push::PUSH_EVENT, view);
        },
    );
    state.push_opened(desk);
    Ok(())
}

/// Opens this computer's reader of its own mailbox, with its record under `data`, over the
/// pairing records and the sync service setting, which are opened first. The record's directory is
/// made when the reader first needs it.
///
/// # Errors
///
/// Returns a local failure when the pairing records or the setting are not open.
pub fn start_mailbox<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    data: &std::path::Path,
) -> Result<()> {
    use std::sync::Arc;

    use tauri::Manager as _;

    let state = app.state::<AppState>();
    let desk = mailbox::MailboxDesk::new(data, state.device()?, state.sync_service()?);
    state.mailbox_opened(Arc::new(desk));
    Ok(())
}

/// The lock orders local calls to emit. It cannot guarantee delivery or order
/// across IPC. A fresh read can recover the current view.
fn publish_the_pairing_view<R: tauri::Runtime>(app: &tauri::AppHandle<R>, device: &device::Device) {
    use tauri::Emitter as _;

    device.publish_view(|view| {
        #[cfg(feature = "testing")]
        told::tap(app, pairing::PAIRING_EVENT, &view);
        app.emit(pairing::PAIRING_EVENT, view).is_ok()
    });
}

/// Opens this computer as a device that pairs, made of `parts` with its records under `data`, and
/// as an owner device whose confirmations `ceremony` answers (a revocation is answered by
/// `revocation_ceremony`, which a phone leaves without one), taking invitations in through `intake`;
/// tells the page about both on [`pairing::PAIRING_EVENT`] and [`pairing::CONFIRMATIONS_EVENT`];
/// and starts both.
///
/// # Errors
///
/// Returns a local failure when this computer's keys or records cannot be opened.
pub fn start_pairing<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    data: &std::path::Path,
    parts: device::Parts,
    ceremony: std::sync::Arc<dyn kr_client::pairing::owner::Ceremony>,
    revocation_ceremony: std::sync::Arc<dyn kr_client::pairing::owner::Ceremony>,
    intake: std::sync::Arc<dyn pairing::IntakePlatform>,
) -> Result<()> {
    use std::sync::Arc;

    use tauri::{Emitter as _, Manager as _};

    prepare_the_copy_folder(app, data);
    let emitter = app.clone();
    let device = device::Device::with(data, parts, move || {
        if let Ok(device) = emitter.state::<AppState>().device() {
            publish_the_pairing_view(&emitter, &device);
        }
        // Every change of the pairing may owe a take-up: a computer that reaches no host takes the
        // first one it pairs with as the one its commands go to, so a phone that has just paired
        // talks to the host it paired with without a second step. This only asks; the decision
        // reads the records itself.
        emitter.state::<AppState>().takeup().wake();
    })?;
    let revocations = revocation::Revocations::new(Arc::clone(&device), revocation_ceremony);
    let emitter = app.clone();
    let owner = owner::Owner::with_rates(
        Arc::clone(&device),
        ceremony,
        acquisition::Rates::PRODUCT,
        move || {
            if let Ok(owner) = emitter.state::<AppState>().owner() {
                let view = owner.view();
                #[cfg(feature = "testing")]
                told::tap(&emitter, pairing::CONFIRMATIONS_EVENT, &view);
                let _ = emitter.emit(pairing::CONFIRMATIONS_EVENT, view);
            }
        },
    );
    let reading = Arc::clone(&intake);
    app.state::<AppState>()
        .opened(Arc::clone(&device), Arc::clone(&owner), intake, revocations);
    // A stop writes the file that keeps the choice of computer under the choice gate, as every
    // other writer does; this is given before the device can end an attempt that a stop marked.
    // The work and then the settle step run under one hold of the gate, so no other act sees the
    // file between them.
    let gated = app.clone();
    device.set_gate(move |work| {
        let state = gated.state::<AppState>();
        state.under_the_choice_gate(|| {
            work();
            drop(state.settle_under_the_gate());
        });
    });
    // The first settle: the device's memory of the host in use starts not known, and this is the
    // step that sets it.
    app.state::<AppState>().settle();
    takeup::start(app);
    device.start();
    owner.start();
    // Where this device reads a code from is asked of the platform without waiting for it, and the
    // page is told when it is known.
    let known = Arc::clone(&device);
    tauri::async_runtime::spawn(async move {
        known.set_sources(reading.sources().await);
    });
    Ok(())
}

/// The event the backend publishes the paths of dropped files on.
pub const DROPPED_EVENT: &str = "kr://dropped";

/// The event the backend publishes on when what it holds for the read check of the disclosed checks
/// changes: a file dialog opens or closes, or a run takes the file. It carries nothing; a screen
/// asks `held_authorised_file` again.
pub const AUTHORISED_FILE_EVENT: &str = "kr://authorised-file";
