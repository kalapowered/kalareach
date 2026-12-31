// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr main`: the one main process of this person. It can be killed at any moment and goes on where
//! it was, because what it knows about a session is kept by the session's holder.

use super::listen::Listener;
use super::{Hub, Staying, attach, list, lock, log, settings, start};
use crate::link;
use crate::paths;
use crate::plugins;
use crate::plugins::apps;
use crate::push;
use crate::start_files;
use crate::system;
use crate::update;
use kr_wire::{Event, Machine, MachineSettings};
use std::fs::File;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
#[cfg(unix)]
use tokio::time::timeout;
use tokio::time::{Instant, sleep, sleep_until};

pub fn main() -> ExitCode {
    let given = |wanted: &str| std::env::args().any(|arg| arg == wanted);
    if given("--watch") {
        return super::watch::watch(false);
    }
    // Nobody watches a main process that a `kr` before 0.1.1427 put on its own, and an
    // update puts the next version in its place. Remove this once none is left. A test, which has a
    // `KR_HOME`, looks after its own.
    #[cfg(unix)]
    if given("--replace")
        && !update::watched()
        && system::is_on_its_own()
        && std::env::var_os("KR_HOME").is_none()
    {
        return super::watch::watch(true);
    }
    // Off until `kr start`, whoever starts this: a login, a service, an update. Before anything
    // else, so that it doesn't count as a failed start of a new version.
    if system::switched_off() {
        return ExitCode::SUCCESS;
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error:#}");
            eprintln!("kr main: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> anyhow::Result<()> {
    let lock = match prepare() {
        // One is running already, and that is what was wanted.
        Ok(None) => return Ok(()),
        Ok(Some(lock)) => lock,
        Err(error) => {
            // A version that doesn't even get this far has to give way too.
            update::on_start();
            return Err(error);
        }
    };
    // Looked at again under the lock: `kr stop` writes the mark and then waits for the lock.
    if system::switched_off() {
        return Ok(());
    }
    // Before anything else: a new version that can't start gives way to the old one. Only the one
    // that got the lock counts as a start.
    update::on_start();
    log::start();
    // Its pipe and the events that ask it for something have names that nobody can know before.
    #[cfg(windows)]
    renumber(&paths::main_socket())?;
    #[cfg(unix)]
    system::room_for_files();
    #[cfg(windows)]
    crate::setup::show_version();
    if let Err(error) = plugins::files::write() {
        tracing::warn!("some programs won't be connected: {error}");
    }
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let ran = runtime.block_on(serve());
    // Not before the runtime has stopped: the lock stands for the tasks too. What they hold, such
    // as the tool that keeps the computer awake, goes with them.
    runtime.shutdown_timeout(Duration::from_secs(5));
    if ran? {
        return Err(update::restart().into());
    }
    drop(lock);
    Ok(())
}

/// Gives the pipe of this socket a number that nobody can guess.
#[cfg(windows)]
pub(super) fn renumber(socket: &std::path::Path) -> std::io::Result<()> {
    let number: String = system::random::<16>().iter().map(|byte| format!("{byte:02x}")).collect();
    kr_hold::windows::pipe::renumber(socket, &number)
}

/// The folders, and the lock that says who the main process is. Nothing if another one has it.
fn prepare() -> anyhow::Result<Option<File>> {
    let lock = lock::folders()?;
    // One that takes over waits for the lock. Windows can't turn one main process into its
    // successor, and elsewhere a child that was just being started may still hold it.
    if std::env::args().any(|arg| arg == "--replace") {
        lock.lock()?;
    // An error is no sign that one runs: it counts as a start that failed.
    } else if !lock::take(&lock)? {
        return Ok(None);
    }
    // On a full disk it runs all the same.
    if let Err(error) = lock::sign(&lock) {
        tracing::warn!("can't write which computer this is: {error}");
    }
    Ok(Some(lock))
}

/// Runs until somebody wants it to end. True if a new version was installed and takes over now.
async fn serve() -> anyhow::Result<bool> {
    let stop = stop_asked()?;
    // Hears the same word once more, for the last look before a new version starts.
    #[cfg(unix)]
    let stop_after_all = stop_asked()?;

    let settings = settings::load();
    let hub = Hub::new(Machine {
        id: String::new(),
        name: settings.name.clone().unwrap_or_else(system::machine_name),
        os: system::os(),
        system: system::system_version(),
        version: update::VERSION.to_owned(),
        home: paths::home().to_string_lossy().into_owned(),
        can_show_windows: system::can_open_windows(),
        updating: false,
        settings: MachineSettings { awake_on_battery: settings.awake_on_battery },
    });
    let listener = super::listen::bind()?;
    let saved = list::load();
    hub.remember(&saved);
    // Before anything is found: the sessions that are still to start keep their numbers.
    let due = start::due(&hub, saved);
    let mut asked_to_end = tokio::spawn(leave_the_list(hub.clone(), stop));
    let new_version = tokio::select! {
        _ = &mut asked_to_end => false,
        () = until_new_version(&hub, listener, due) => true,
    };
    if !new_version {
        update::stopped();
    }
    hub.save_all().await;
    if new_version {
        // The new version reads it: what changed a moment ago is not to be lost.
        hub.keep_listed(list::load());
        write_list(&hub);
    }
    if let Some(link) = hub.link() {
        link.stopping().await;
    }
    if !new_version {
        return Ok(false);
    }
    let ends = hub.frozen();
    #[cfg(unix)]
    let ends = ends || ends_now(stop_after_all).await;
    if ends {
        let _ = asked_to_end.await;
        update::stopped();
    }
    Ok(!ends)
}

/// Waits for the word to end, from the start on. From then on the list of sessions stays as it is,
/// whatever ends: the computer may be shutting down, which ends the sessions too.
async fn leave_the_list(hub: Arc<Hub>, stop: impl Future<Output = ()>) {
    stop.await;
    // After `kr stop` nobody notes who types, and the computer may restart before `kr start`.
    if system::switched_off() {
        hub.keep_listed(list::load());
        hub.count_as_used();
        write_list(&hub);
    }
    hub.freeze();
}

fn write_list(hub: &Hub) {
    if let Err(error) = list::save(hub) {
        tracing::warn!("couldn't write the list of sessions: {error}");
    }
}

/// Whether somebody wants it to end after all, asked last: a new version that starts while the
/// computer shuts down would take the sessions that this ends for closed ones, and never hear of
/// its own end.
#[cfg(unix)]
async fn ends_now(stop: impl Future<Output = ()>) -> bool {
    // From here on the word ends this process by itself, up to where the new version listens.
    for signal in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: only gives the signal back what it does by itself.
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
    // One that came before that is heard by the time that a timer is, however busy the computer is
    // as it shuts down. So this asks for the signal itself, and not whether another task has.
    timeout(Duration::from_millis(100), stop).await.is_ok()
}

/// All that a main process does. It returns once a new version is installed and may take over.
async fn until_new_version(hub: &Arc<Hub>, listener: Listener, mut due: Vec<list::Entry>) {
    tokio::spawn(super::serve::accept(hub.clone(), listener));
    super::guard::start(hub.clone());

    // Early, so that a fault further down can still be fixed by an update.
    let (updating, busy) = (hub.clone(), hub.clone());
    let installed = tokio::spawn(update::follow(
        move |on| {
            updating.update_machine(|machine| machine.updating = on);
        },
        move || busy.in_a_code(),
    ));

    for id in attach::all(hub).await {
        hub.keep_silent(&id);
        // It is there, so it must not start a second time.
        due.retain(|entry| entry.id != id);
        tokio::spawn(attach::keep_trying(hub.clone(), id));
    }
    // What was open before the computer restarted starts again, without holding up the phones.
    tokio::spawn(start::restore(hub.clone(), due));
    tokio::spawn(list::keep(hub.clone()));
    hub.list.notify_one();
    let phones = match link::start(hub.clone()).await {
        Ok(link) => {
            hub.set_link(link.clone());
            Some(link)
        }
        Err(error) => {
            tracing::error!("no connection for phones: {error:#}");
            hub.set_no_link(format!("{error:#}"));
            None
        }
    };
    tokio::spawn(apps::follow(hub.clone()));
    tokio::spawn(push::run(hub.clone()));
    tokio::spawn(stay_awake(hub.clone()));
    // Setup has macOS ask about the folders once a phone is paired. Where that was for a `kr` in
    // another place, this is the moment to ask, and not when a phone needs a file and nobody is at
    // the computer. What was answered isn't asked again. Only from the one that launchd starts: for
    // one that a window started, macOS would ask in the name of the window's app.
    #[cfg(target_os = "macos")]
    if system::just_logged_in()
        && !update::watched()
        && hub.link().is_some_and(|link| !link.phones().is_empty())
    {
        tokio::spawn(system::ask_for_folders());
    }
    if system::expects_screen() {
        tokio::spawn(follow_screen(hub.clone()));
    }
    // A new version is on trial. It passes once phones can get in: otherwise the one before comes
    // back.
    match phones {
        Some(link) => {
            tokio::spawn(async move {
                link.listening().await;
                update::healthy(super::guard::answers_now);
            });
        }
        // Not passing the trial doesn't excuse the shells from loading what fits this version.
        None => {
            if let Err(error) = start_files::write_files() {
                tracing::warn!("shell files: {error}");
            }
        }
    }
    tracing::info!("kr {} runs", update::VERSION);

    let _ = installed.await;
}

/// Somebody wants the main process to end.
#[cfg(unix)]
fn stop_asked() -> std::io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut stop = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = stop.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}

#[cfg(windows)]
fn stop_asked() -> std::io::Result<impl Future<Output = ()>> {
    use tokio::signal::windows::{ctrl_c, ctrl_logoff, ctrl_shutdown};
    let mut asked = system::asked("stop")?;
    let (mut interrupt, mut logoff, mut shutdown) = (ctrl_c()?, ctrl_logoff()?, ctrl_shutdown()?);
    Ok(async move {
        tokio::select! {
            _ = asked.recv() => {}
            _ = interrupt.recv() => {}
            _ = logoff.recv() => {}
            _ = shutdown.recv() => {}
        }
    })
}

/// People log in and out at a desktop without a word to this process, and a phone offers a window
/// only where one can open.
async fn follow_screen(hub: Arc<Hub>) {
    loop {
        // Sooner while nobody is logged in: sessions may wait for it.
        let wait = if hub.machine().can_show_windows { 60 } else { 5 };
        sleep(Duration::from_secs(wait)).await;
        if let Ok(shows) = tokio::task::spawn_blocking(system::can_open_windows).await {
            hub.update_machine(|machine| machine.can_show_windows = shows);
        }
    }
}

/// Seconds until it is looked at again whether the computer is kept awake. WSL stops 15 s after
/// what holds it ends, so there it is soon.
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
fn look_every(holding: bool) -> u64 {
    #[cfg(target_os = "linux")]
    if holding && system::wsl_distro().is_some() {
        return 5;
    }
    60
}

/// Keeps the computer awake so that a phone can reach it at any time: on mains power for as long
/// as a phone is paired, busy or not, and on battery only if the person asked for that.
async fn stay_awake(hub: Arc<Hub>) {
    let Some(link) = hub.link() else { return };
    let mut paired_now = link.tells();
    let mut awake: Option<(bool, system::Awake)> = None;
    let (mut now, mut changes) = hub.watch();
    loop {
        let on_battery_too = now.machine.settings.awake_on_battery;
        let stale = |(as_set, awake): &mut (bool, system::Awake)| {
            *as_set != on_battery_too || !awake.holds()
        };
        if awake.as_mut().is_some_and(stale) {
            awake = None;
        }
        let state = if link.phones().is_empty() {
            Staying::NoPhone
        } else if !on_battery_too && system::on_battery_now() {
            Staying::OnBattery
        } else {
            if awake.is_none() {
                awake = system::keep_awake(on_battery_too).map(|awake| (on_battery_too, awake));
                // Long enough for a tool that isn't let in to have ended.
                sleep(Duration::from_millis(500)).await;
            }
            let holds =
                awake.as_mut().is_some_and(|(_, awake)| awake.holds() && awake.windows_holds());
            match (holds, on_battery_too) {
                (false, _) => Staying::Cannot,
                (true, true) => Staying::Always,
                (true, false) => Staying::PluggedIn,
            }
        };
        if matches!(state, Staying::NoPhone | Staying::OnBattery) {
            awake = None;
        }
        hub.set_awake(state);
        // Whoever unplugs a laptop or removes a phone sends no word, so it is looked at again
        // after a while.
        let next = Instant::now() + Duration::from_secs(look_every(awake.is_some()));
        loop {
            tokio::select! {
                change = changes.recv() => match change {
                    Ok(Event::Machine { .. }) | Err(RecvError::Lagged(_)) => break,
                    Ok(_) => {}
                    Err(RecvError::Closed) => return,
                },
                Ok(_) = paired_now.recv() => break,
                () = sleep_until(next) => break,
            }
        }
        (now, changes) = hub.watch();
    }
}
