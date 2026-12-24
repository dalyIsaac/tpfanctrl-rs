use std::path::PathBuf;

pub const USAGE: &str = "\
Usage: tpfanctrl [options]

  --demo               Use a simulated laptop instead of real hardware
  --minimized          Start in the notification area
  --config <file>      Use this configuration file
  --force              Run on machines that are not recognised as ThinkPads
  --install-startup    Start automatically when you log on
  --uninstall-startup  Undo --install-startup
  --help               Show this text";

/// Internal: run as the second process described in `watchdog.rs`.
pub const WATCHDOG: &str = "--watchdog";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Args {
    pub demo: bool,
    pub minimized: bool,
    pub force: bool,
    pub config: Option<PathBuf>,
    pub action: Action,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub enum Action {
    #[default]
    Run,
    InstallStartup,
    UninstallStartup,
    Help,
    Watchdog,
}

impl Args {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut parsed = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--demo" => parsed.demo = true,
                "--minimized" => parsed.minimized = true,
                "--force" => parsed.force = true,
                "--config" => {
                    let path = args.next().ok_or("--config needs a file name")?;
                    parsed.config = Some(path.into());
                }
                "--install-startup" => parsed.action = Action::InstallStartup,
                "--uninstall-startup" => parsed.action = Action::UninstallStartup,
                WATCHDOG => parsed.action = Action::Watchdog,
                "--help" | "-h" | "/?" => parsed.action = Action::Help,
                other => return Err(format!("Unknown option {other}")),
            }
        }
        Ok(parsed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Args, String> {
        Args::parse(line.split_whitespace().map(String::from))
    }

    #[test]
    fn parses() {
        assert_eq!(parse(""), Ok(Args::default()));
        let args = parse("--demo --config a.ini --minimized").unwrap();
        assert!(args.demo && args.minimized && !args.force);
        assert_eq!(args.config, Some("a.ini".into()));
        assert_eq!(
            parse("--install-startup").unwrap().action,
            Action::InstallStartup
        );
    }

    #[test]
    fn rejects_mistakes() {
        assert!(parse("--dmeo").is_err());
        assert!(parse("--config").is_err());
    }
}
