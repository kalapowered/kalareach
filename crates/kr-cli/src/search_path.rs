//! The search path a command reports to this host's control daemon.
//!
//! The daemon looks for agent programs on the search path of a `kr` command that the user ran,
//! which only that command knows. `kr setup`, `kr doctor` and a bare `kr` send their own `PATH`
//! once at their start. A command that cannot reach the daemon, or whose report the daemon refuses,
//! goes on and says nothing.

use kr_ipc::paths::HostPaths;
use kr_protocol::agent_programs::{HostSearchPathReportParams, HostSearchPathReportResult};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::method::Method;

use crate::error::Result;

/// The directories of this command's own `PATH`, in order. An entry that is not text is left out.
fn directories() -> Vec<String> {
    std::env::var_os("PATH")
        .map(|path| {
            std::env::split_paths(&path)
                .filter_map(|directory| directory.to_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Sends this command's `PATH` to the control daemon of this installation's environment, once. A
/// refused report changes nothing; one whose answer is lost or late can have been applied. No
/// failure is told, and a daemon that does not answer within the time a listening daemon is given
/// holds the command no longer than that.
pub async fn report(paths: &HostPaths) {
    let _ = tokio::time::timeout(crate::startup::ANSWER_BOUND, send(paths)).await;
}

async fn send(paths: &HostPaths) -> Result<()> {
    // The daemon drops every entry that is not absolute, so a `PATH` with none would replace the
    // record with an empty one, and every package would read as not found until the next report.
    let directories = directories();
    if !directories
        .iter()
        .any(|directory| std::path::Path::new(directory).is_absolute())
    {
        return Ok(());
    }
    // Only an identity that is already recorded is read. A host with none has no daemon to tell, and
    // this command must not make the identity or its folders before `kr setup` reads them.
    let Some(environment_id) = paths.recorded_environment_id()? else {
        return Ok(());
    };
    let environment = paths.environment(environment_id);
    let mut client = crate::resolve::open_controller(&environment, crate::build_id()).await?;
    let _: HostSearchPathReportResult = crate::bind::mutate(
        &mut client,
        Method::HostSearchPathReport,
        ActionTarget::environment(environment_id),
        &HostSearchPathReportParams { directories },
    )
    .await?;
    Ok(())
}
