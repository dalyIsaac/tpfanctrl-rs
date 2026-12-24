use std::path::PathBuf;

pub const USAGE: &str = "\
Usage: tpfanctrl [options]

  --demo               Use a simulated laptop instead of real hardware
  --minimized          Start in the notification area
  --config <file>      Use this configuration file
  --force              Run on machines that are not recognised as ThinkPads
  --install-startup    Start automatically when you log on, with the other options given
  --uninstall-startup  Undo --install-startup
  --help               Show this text";

pub const INSTALL_STARTUP: &str = "--install-startup";
pub const UNINSTALL_STARTUP: &str = "--uninstall-startup";
/// Internal: run as the second process described in `tpfan_core::watchdog`.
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
                INSTALL_STARTUP => parsed.action = Action::InstallStartup,
                UNINSTALL_STARTUP => parsed.action = Action::UninstallStartup,
                WATCHDOG => parsed.action = Action::Watchdog,
                "--help" | "-h" | "/?" => parsed.action = Action::Help,
                other => return Err(format!("Unknown option {other}")),
            }
        }
        Ok(parsed)
    }

    /// The options for starting the program again, from any directory.
    pub fn to_options(&self) -> Vec<String> {
        let mut options = vec![];
        for (set, option) in [
            (self.demo, "--demo"),
            (self.minimized, "--minimized"),
            (self.force, "--force"),
        ] {
            if set {
                options.push(option.to_string());
            }
        }
        if let Some(path) = &self.config {
            let path = std::path::absolute(path).unwrap_or_else(|_| path.clone());
            options.extend(["--config".into(), path.to_string_lossy().into_owned()]);
        }
        options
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
    fn options_do_not_depend_on_the_directory() {
        let options = parse("--config a.ini --force").unwrap().to_options();
        assert_eq!(options[..2], ["--force", "--config"]);
        let path = std::path::Path::new(&options[2]);
        assert!(path.is_absolute() && path.ends_with("a.ini"));
        let again = Args::parse(options.clone()).unwrap();
        assert_eq!(again.to_options(), options);
    }

    #[test]
    fn rejects_mistakes() {
        assert!(parse("--dmeo").is_err());
        assert!(parse("--config").is_err());
    }
}
