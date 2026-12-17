//! Installation as a scheduled task that starts the helper, elevated, at each logon of the player.
//!
//! A task rather than a service: the capture needs administrator rights, which a task with the highest run level gets
//! without a UAC prompt at each start, and it runs in the player's session (so it writes to their LOCALAPPDATA).

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const TASK_NAME: &str = "sot-server";
/// CREATE_NO_WINDOW: schtasks is a console program, do not flash a window.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn schtasks(args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("schtasks.exe").args(args).creation_flags(CREATE_NO_WINDOW).output()
}

pub fn is_installed() -> bool {
    schtasks(&["/Query", "/TN", TASK_NAME]).map(|out| out.status.success()).unwrap_or(false)
}

/// Where the installed copy of the executable lives: %LOCALAPPDATA%\Programs\sot-server\sot-server.exe, so the
/// downloaded file can be deleted.
pub fn installed_exe(status_dir: &Path) -> PathBuf {
    let local_app_data = status_dir.parent().unwrap_or(status_dir);
    local_app_data.join("Programs").join("sot-server").join("sot-server.exe")
}

fn xml_escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn task_xml(user: &str, exe: &Path, status_dir: &Path) -> String {
    let user = xml_escape(user);
    let command = xml_escape(&exe.to_string_lossy());
    let arguments = xml_escape(&format!("--run --status-dir \"{}\"", status_dir.to_string_lossy()));
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Detects the Sea of Thieves server you are connected to, for the streamdeck-sot Stream Deck plugin.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>3</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>
      <Arguments>{arguments}</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

/// Stops the running task, if any, and gives its process time to exit (to release the executable).
fn stop_task() {
    let _ = schtasks(&["/End", "/TN", TASK_NAME]);
    std::thread::sleep(Duration::from_millis(800));
}

/// Elevated part of the installation: copy the executable, register the task, start it.
pub fn install_elevated(status_dir: &Path, user: &str) -> Result<(), String> {
    stop_task();

    let target = installed_exe(status_dir);
    let current = std::env::current_exe().map_err(|e| format!("current exe: {e}"))?;
    if current != target {
        std::fs::create_dir_all(target.parent().unwrap()).map_err(|e| format!("create {}: {e}", target.display()))?;
        let mut copied = std::fs::copy(&current, &target);
        for _ in 0..5 {
            if copied.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
            copied = std::fs::copy(&current, &target);
        }
        copied.map_err(|e| format!("copy to {}: {e}", target.display()))?;
    }

    // schtasks reads task XML reliably as UTF-16 LE with a byte order mark.
    let xml = task_xml(user, &target, status_dir);
    let mut bytes = vec![0xFF, 0xFE];
    for unit in xml.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let xml_path = std::env::temp_dir().join("sot-server-task.xml");
    std::fs::write(&xml_path, bytes).map_err(|e| format!("write {}: {e}", xml_path.display()))?;
    let created = schtasks(&["/Create", "/TN", TASK_NAME, "/XML", &xml_path.to_string_lossy(), "/F"]);
    let _ = std::fs::remove_file(&xml_path);
    let created = created.map_err(|e| format!("schtasks: {e}"))?;
    if !created.status.success() {
        return Err(format!(
            "schtasks /Create failed: {}{}",
            String::from_utf8_lossy(&created.stdout),
            String::from_utf8_lossy(&created.stderr)
        ));
    }
    let _ = schtasks(&["/Run", "/TN", TASK_NAME]);
    Ok(())
}

/// Elevated part of the removal: stop and delete the task, remove the installed copy and the status file (so the
/// plugin shows "not installed").
pub fn uninstall_elevated(status_dir: &Path) -> Result<(), String> {
    stop_task();
    let deleted = schtasks(&["/Delete", "/TN", TASK_NAME, "/F"]).map_err(|e| format!("schtasks: {e}"))?;
    let _ = std::fs::remove_file(status_dir.join("status.json"));
    let target = installed_exe(status_dir);
    if std::env::current_exe().ok().as_deref() != Some(target.as_path()) {
        let _ = std::fs::remove_file(&target);
        let _ = std::fs::remove_dir(target.parent().unwrap());
    }
    if deleted.status.success() {
        Ok(())
    } else {
        Err(format!("schtasks /Delete failed: {}", String::from_utf8_lossy(&deleted.stderr)))
    }
}
