//! Definition of the Task Scheduler entry that starts tpfanctrl at logon.
//!
//! The usual "Startup" folder cannot start elevated programs without a prompt. The XML form is
//! needed because `schtasks` alone cannot turn off two defaults that make no sense for fan
//! control: not running on battery, and stopping after three days.

pub const TASK_NAME: &str = "tpfanctrl";

/// `arguments` must already be quoted as a command line.
pub fn task_xml(exe: &str, arguments: &str, user: &str) -> String {
    let dir = exe.rsplit_once('\\').map_or("", |(dir, _)| dir);
    let [exe, arguments, dir, user] = [exe, arguments, dir, user].map(escape);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>
    <LogonTrigger>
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
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>{arguments}</Arguments>
      <WorkingDirectory>{dir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_the_task() {
        let xml = task_xml(r"C:\Tools & Co\tpfanctrl.exe", r#""--minimized""#, r"PC\me");
        assert!(xml.contains(r#"<Arguments>"--minimized"</Arguments>"#));
        assert!(xml.contains(r"<Command>C:\Tools &amp; Co\tpfanctrl.exe</Command>"));
        assert!(xml.contains(r"<WorkingDirectory>C:\Tools &amp; Co</WorkingDirectory>"));
        assert_eq!(xml.matches(r"<UserId>PC\me</UserId>").count(), 2);
    }
}
