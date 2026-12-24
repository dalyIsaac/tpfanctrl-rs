//! What the tray icon says and offers. The app only has to draw it.

use crate::smart::{self, FULL_SPEED};
use crate::{Command, Config, Mode, Snapshot};

/// Windows cuts tooltips off at 127 UTF-16 units.
const MAX_TOOLTIP: usize = 127;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Engine(Command),
    ToggleWindow,
    OpenConfig,
    ReloadConfig,
    Exit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Separator,
    /// Information only.
    Label(String),
    Action {
        label: String,
        action: Action,
        checked: bool,
        enabled: bool,
    },
    Submenu {
        label: String,
        checked: bool,
        enabled: bool,
        items: Vec<Item>,
    },
}

pub fn fan_summary(snapshot: &Snapshot) -> String {
    let [fan1, fan2] = snapshot.rpm;
    let speed = if fan2 == 0 {
        format!("{fan1} RPM")
    } else {
        format!("{fan1} / {fan2} RPM")
    };
    format!("{speed} · {}", smart::describe_level(snapshot.fan_ctrl))
}

pub fn mode_summary(snapshot: &Snapshot, config: &Config) -> String {
    let mode = match snapshot.mode {
        Mode::Smart => config.profiles[snapshot.profile.min(config.profiles.len() - 1)]
            .name
            .clone(),
        mode => mode.label().into(),
    };
    if snapshot.read_only && !snapshot.ready && snapshot.fault.is_none() {
        "Waiting to start".into()
    } else if snapshot.read_only {
        "Monitoring only".into()
    } else if snapshot.held {
        format!("{mode} (paused)")
    } else {
        mode
    }
}

/// Who controls the fan, in a sentence.
pub fn explanation(snapshot: &Snapshot) -> &'static str {
    if snapshot.read_only {
        "Nothing is changed."
    } else if snapshot.held {
        "The firmware controls the fan until the lid is open."
    } else {
        match snapshot.mode {
            Mode::Bios => "The firmware controls the fan.",
            Mode::Smart => "The fan follows the curve below.",
            Mode::Manual => "Until it gets too hot.",
        }
    }
}

pub fn tooltip(snapshot: &Snapshot, config: &Config) -> String {
    let text = if let Some(fault) = &snapshot.fault {
        format!("tpfanctrl\n{fault}")
    } else if let Some(temp) = snapshot.max_temp {
        format!(
            "{} ({})\n{}\n{}",
            snapshot.unit.format(temp),
            snapshot.max_sensor_name(),
            fan_summary(snapshot),
            mode_summary(snapshot, config)
        )
    } else {
        "tpfanctrl\nWaiting for the first reading".into()
    };
    truncate_utf16(&text, MAX_TOOLTIP)
}

pub fn menu(snapshot: &Snapshot, config: &Config, window_visible: bool) -> Vec<Item> {
    let mut items = vec![];

    if let Some(fault) = &snapshot.fault {
        items.push(Item::Label(fault.clone()));
        items.push(Item::Separator);
    }
    for (i, sensor) in snapshot.sensors.iter().enumerate() {
        if let Some(temp) = sensor.temp {
            let hottest = if snapshot.max_sensor == Some(i) {
                "  (hottest)"
            } else {
                ""
            };
            items.push(Item::Label(format!(
                "{}\t{}{hottest}",
                sensor.name,
                snapshot.unit.format(temp)
            )));
        }
    }
    if snapshot.ready {
        items.push(Item::Label(format!("fan\t{}", fan_summary(snapshot))));
        items.push(Item::Separator);
    }

    let enabled = !snapshot.read_only;
    let engine = |label: String, command, checked| Item::Action {
        label,
        action: Action::Engine(command),
        checked,
        enabled,
    };
    items.push(engine(
        "BIOS".into(),
        Command::SetMode(Mode::Bios),
        snapshot.mode == Mode::Bios,
    ));
    for (i, profile) in config.profiles.iter().enumerate() {
        items.push(engine(
            profile.name.clone(),
            Command::SetProfile(i),
            snapshot.mode == Mode::Smart && snapshot.profile == i,
        ));
    }
    let manual = snapshot.mode == Mode::Manual;
    items.push(Item::Submenu {
        label: "Manual".into(),
        checked: manual,
        enabled,
        items: (0..=7)
            .chain([FULL_SPEED])
            .map(|level| {
                engine(
                    smart::describe_level(level),
                    Command::SetManual(level),
                    manual && snapshot.manual_level == level,
                )
            })
            .collect(),
    });

    let action = |label: &str, action| Item::Action {
        label: label.into(),
        action,
        checked: false,
        enabled: true,
    };
    items.extend([
        Item::Separator,
        action(
            if window_visible {
                "Hide window"
            } else {
                "Show window"
            },
            Action::ToggleWindow,
        ),
        action("Edit configuration", Action::OpenConfig),
        action("Reload configuration", Action::ReloadConfig),
        Item::Separator,
        action("Exit", Action::Exit),
    ]);
    items
}

fn truncate_utf16(text: &str, max: usize) -> String {
    let mut len = 0;
    text.chars()
        .take_while(|c| {
            len += c.len_utf16();
            len <= max
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SensorReading;

    fn snapshot() -> Snapshot {
        let sensor = |name: &str, temp| SensorReading {
            name: name.into(),
            register: 0,
            temp,
            ignored: false,
        };
        Snapshot {
            ready: true,
            sensors: vec![
                sensor("cpu", Some(72)),
                sensor("aps", None),
                sensor("gpu", Some(60)),
            ],
            max_temp: Some(72),
            max_sensor: Some(0),
            fan_ctrl: 3,
            rpm: [3100, 2900],
            mode: Mode::Smart,
            ..Snapshot::default()
        }
    }

    fn two_profiles() -> Config {
        Config::parse("Level=50 0\nMenuLabelSM1=Normal/\nLevel2=40 1\nMenuLabelSM2=Cool/\n").0
    }

    fn find<'a>(items: &'a [Item], wanted: &str) -> &'a Item {
        items
            .iter()
            .find(|item| match item {
                Item::Action { label, .. } | Item::Submenu { label, .. } => label == wanted,
                _ => false,
            })
            .unwrap_or_else(|| panic!("no {wanted}"))
    }

    fn is_checked(item: &Item) -> bool {
        match item {
            Item::Action { checked, .. } | Item::Submenu { checked, .. } => *checked,
            _ => false,
        }
    }

    #[test]
    fn tooltip_shows_the_essentials() {
        assert_eq!(
            tooltip(&snapshot(), &two_profiles()),
            "72 °C (cpu)\n3100 / 2900 RPM · Level 3\nNormal"
        );
    }

    #[test]
    fn tooltip_fits_the_windows_limit() {
        let s = Snapshot {
            fault: Some("💥".repeat(100)),
            ..snapshot()
        };
        assert!(tooltip(&s, &two_profiles()).encode_utf16().count() <= MAX_TOOLTIP);
    }

    #[test]
    fn single_fan_models_show_one_speed() {
        let s = Snapshot {
            rpm: [3100, 0],
            fan_ctrl: 0x80,
            ..snapshot()
        };
        assert_eq!(fan_summary(&s), "3100 RPM · BIOS");
    }

    #[test]
    fn menu_lists_present_sensors() {
        let labels: Vec<_> = menu(&snapshot(), &two_profiles(), false)
            .into_iter()
            .filter_map(|item| match item {
                Item::Label(label) => Some(label),
                _ => None,
            })
            .collect();
        assert_eq!(
            labels,
            [
                "cpu\t72 °C  (hottest)",
                "gpu\t60 °C",
                "fan\t3100 / 2900 RPM · Level 3"
            ]
        );
    }

    #[test]
    fn exactly_the_current_mode_is_checked() {
        let config = two_profiles();
        let names = ["BIOS", "Normal", "Cool", "Manual"];
        for (mode, profile, expected) in [
            (Mode::Bios, 0, "BIOS"),
            (Mode::Smart, 0, "Normal"),
            (Mode::Smart, 1, "Cool"),
            (Mode::Manual, 1, "Manual"),
        ] {
            let s = Snapshot {
                mode,
                profile,
                ..snapshot()
            };
            let items = menu(&s, &config, false);
            let checked: Vec<_> = names
                .into_iter()
                .filter(|name| is_checked(find(&items, name)))
                .collect();
            assert_eq!(checked, [expected]);
        }
    }

    #[test]
    fn manual_levels_can_be_chosen_directly() {
        let s = Snapshot {
            mode: Mode::Manual,
            manual_level: 64,
            ..snapshot()
        };
        let items = menu(&s, &two_profiles(), false);
        let Item::Submenu { items, .. } = find(&items, "Manual") else {
            panic!()
        };
        assert_eq!(items.len(), 9);
        assert!(is_checked(find(items, "Full speed")));
        assert!(!is_checked(find(items, "Level 7")));
    }

    #[test]
    fn monitoring_only_disables_control_but_not_exit() {
        let s = Snapshot {
            read_only: true,
            ..snapshot()
        };
        let items = menu(&s, &two_profiles(), true);
        for name in ["BIOS", "Normal", "Manual"] {
            assert!(matches!(
                find(&items, name),
                Item::Action { enabled: false, .. } | Item::Submenu { enabled: false, .. }
            ));
        }
        for name in ["Exit", "Hide window"] {
            assert!(matches!(
                find(&items, name),
                Item::Action { enabled: true, .. }
            ));
        }
    }
}
