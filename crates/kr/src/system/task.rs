// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The scheduled task that starts the main process when the person signs in to Windows. It needs
//! no administrator rights. `conhost --headless` gives it a console that nobody sees.

use super::service::quiet;
use crate::paths;
use anyhow::{Context, bail};
use std::process::Command;

/// One for each person on the computer.
fn name() -> String {
    let person = std::env::var("USERNAME").unwrap_or_default();
    format!("KalaReach ({person})")
}

fn schtasks() -> Command {
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    Command::new(std::path::Path::new(&windows).join(r"System32\schtasks.exe"))
}

pub fn install() -> anyhow::Result<()> {
    let text = |value: &str| value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let user = text(&kr_hold::windows::sys::user_sid()?);
    let kr = text(&paths::this_kr().to_string_lossy());
    let folder = text(&paths::root().to_string_lossy());
    let (company, product) = (text(kr_brand::COMPANY), kr_brand::NAME);
    // Who may change the task: administrators, Windows and the person. Without the last, one that was
    // added from a window run as administrator would stay when they update or uninstall.
    let rights = format!("D:(A;;FA;;;BA)(A;;FA;;;SY)(A;;FA;;;{user})");
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>{company}</Author>
    <Description>Starts {product} when you sign in, so that your phone can reach this computer. To remove it: kr uninstall</Description>
    <SecurityDescriptor>{rights}</SecurityDescriptor>
  </RegistrationInfo>
  <Triggers><LogonTrigger><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author">
    <UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel>
  </Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd></IdleSettings>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
    <RestartOnFailure><Interval>PT1M</Interval><Count>3</Count></RestartOnFailure>
  </Settings>
  <Actions Context="Author"><Exec>
    <Command>conhost.exe</Command>
    <Arguments>--headless "{kr}" main --watch</Arguments>
    <WorkingDirectory>{folder}</WorkingDirectory>
  </Exec></Actions>
</Task>
"#
    );
    // schtasks reads UTF-16.
    let bytes: Vec<u8> =
        std::iter::once(0xfeff).chain(xml.encode_utf16()).flat_map(u16::to_le_bytes).collect();
    std::fs::create_dir_all(paths::run())?;
    let file = paths::run().join("task.xml");
    std::fs::write(&file, bytes)?;
    let done = schtasks()
        .args(["/create", "/f", "/tn", &name(), "/xml"])
        .arg(&file)
        .output()
        .context("couldn't run schtasks")?;
    let _ = std::fs::remove_file(&file);
    if !done.status.success() {
        let why = String::from_utf8_lossy(&done.stderr);
        bail!("Windows didn't add the task that starts KalaReach: {}", why.trim());
    }
    Ok(())
}

/// Writes the task again where there is one, so that an update can change how it starts `kr`.
pub fn refresh() {
    // The task isn't for the home of a test.
    if std::env::var_os("KR_HOME").is_none()
        && quiet(schtasks().args(["/query", "/tn", &name()]))
        && let Err(error) = install()
    {
        tracing::warn!("{error:#}");
    }
}

/// Starts it now. It runs only where the person is signed in at the screen or by remote desktop.
pub fn run() -> bool {
    quiet(schtasks().args(["/run", "/tn", &name()]))
}

pub fn remove() -> anyhow::Result<()> {
    if quiet(schtasks().args(["/query", "/tn", &name()]))
        && !quiet(schtasks().args(["/delete", "/f", "/tn", &name()]))
    {
        bail!("couldn't remove the task \"{}\"", name());
    }
    Ok(())
}
