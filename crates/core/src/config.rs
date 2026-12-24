//! `TPFanControl.ini`, compatible with TPFanCtrl2.

use crate::smart::{BIOS, FULL_SPEED, Level};
use crate::units::Unit;
use std::ops::Range;

pub const FILE_NAME: &str = "TPFanControl.ini";
pub const SENSOR_COUNT: usize = 12;

const DEFAULT_SENSOR_NAMES: [&str; SENSOR_COUNT] = [
    "cpu", "aps", "crd", "gpu", "bat", "x7d", "bat", "x7f", "bus", "pci", "pwr", "xc3",
];

/// At this lowest "Smart 1" temperature or above, the file is taken to be in °F.
pub(crate) const FAHRENHEIT_THRESHOLD: i32 = 80;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SensorOffset {
    /// Subtracted from the reading.
    pub offset: i32,
    /// Raw temperatures within this inclusive range are left alone.
    pub except: Option<(i32, i32)>,
}

impl SensorOffset {
    pub fn apply(&self, raw: i32) -> i32 {
        match self.except {
            Some((min, max)) if (min..=max).contains(&raw) => raw,
            _ => raw - self.offset,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyAction {
    Bios,
    Manual,
    Smart,
    Smart1,
    Smart2,
    ToggleBiosSmart,
    ToggleBiosManual,
    ToggleManualSmart,
    ToggleProfiles,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub action: HotkeyAction,
    /// `MOD_*` flags as `RegisterHotKey` takes them.
    pub modifiers: u32,
    pub virtual_key: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub levels: Vec<Level>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// 0 = only monitor; otherwise the start mode: 1 = BIOS, 2 = smart, 3 = manual.
    pub active: u8,
    pub manual_level: u8,
    /// Manual mode ends above this temperature.
    pub manual_exit_temp: i32,
    pub cycle_secs: u64,
    /// One or two profiles, never empty.
    pub profiles: Vec<Profile>,
    pub full_speed_is_normal: bool,
    /// Yellow, orange and red.
    pub icon_levels: [i32; 3],
    pub icon_shows_fan: bool,
    pub sensor_names: [String; SENSOR_COUNT],
    pub sensor_offsets: [SensorOffset; SENSOR_COUNT],
    pub ignored_sensors: Vec<String>,
    pub use_offsets: bool,
    pub use_twr: bool,
    pub no_ext_sensors: bool,
    pub show_all_sensors: bool,
    pub max_read_errors: u32,
    pub start_minimized: bool,
    pub stay_on_top: bool,
    pub balloons: bool,
    pub log_to_file: bool,
    pub log_to_csv: bool,
    /// Frequency in Hz and duration in ms.
    pub beep: Option<(u32, u32)>,
    pub process_priority: u8,
    pub start_delay_uptime_secs: u64,
    pub start_delay_secs: u64,
    pub hotkeys: Vec<Hotkey>,
    pub unit: Unit,
    /// Whether `unit` depends on the lowest temperature of the first profile. It does not if that is
    /// `Level2`, or if the file has an invalid `Level` before the valid ones.
    pub curve_sets_unit: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            active: 2,
            manual_level: 7,
            manual_exit_temp: 80,
            cycle_secs: 5,
            profiles: vec![Profile {
                name: "Smart".into(),
                levels: vec![
                    Level::new(50, 0),
                    Level::new(55, 3),
                    Level::new(60, 5),
                    Level::new(65, 7),
                    Level::new(70, BIOS),
                ],
            }],
            full_speed_is_normal: false,
            icon_levels: [50, 55, 60],
            icon_shows_fan: false,
            sensor_names: DEFAULT_SENSOR_NAMES.map(String::from),
            sensor_offsets: Default::default(),
            ignored_sensors: vec![],
            use_offsets: false,
            use_twr: false,
            no_ext_sensors: false,
            show_all_sensors: false,
            max_read_errors: 10,
            start_minimized: false,
            stay_on_top: false,
            balloons: true,
            log_to_file: false,
            log_to_csv: false,
            beep: None,
            process_priority: 2,
            start_delay_uptime_secs: 0,
            start_delay_secs: 0,
            hotkeys: vec![],
            unit: Unit::Celsius,
            curve_sets_unit: true,
        }
    }
}

impl Config {
    /// Parses a file. Unknown keys are ignored, as TPFanCtrl2 does; values that would be unsafe
    /// or meaningless are dropped with a warning.
    pub fn parse(text: &str) -> (Config, Vec<String>) {
        let mut config = Config::default();
        let mut warnings = vec![];
        let mut levels = [vec![], vec![]];
        let mut labels = ["Smart 1".to_string(), "Smart 2".to_string()];
        let mut manual_exit = None;
        let mut icon_levels = None;
        let mut first_temp = None;
        let mut first_temp_is_valid = true;

        for (index, line) in text.lines().enumerate() {
            let Some((key, value)) = key_and_value(line) else {
                continue;
            };
            let mut warn =
                |message: String| warnings.push(format!("Line {}: {message}", index + 1));
            let int = || leading_ints(value).first().copied().unwrap_or(0);
            let flag = || int() != 0;
            let unsigned = || int().max(0) as u64;

            match key.as_str() {
                "active" => config.active = int().clamp(0, 3) as u8,
                "manfanspeed" => match parse_fan(int()) {
                    Ok(level) => config.manual_level = level,
                    Err(message) => warn(message),
                },
                "manmodeexit" => manual_exit = Some(int()),
                "cycle" => config.cycle_secs = unsigned().clamp(1, 60),
                "level" | "level2" => {
                    let level = parse_level(value);
                    if key == "level" && first_temp.is_none() {
                        first_temp = leading_ints(value).first().copied();
                        first_temp_is_valid = first_temp.is_none() || level.is_ok();
                    }
                    match level {
                        Ok(level) => levels[usize::from(key == "level2")].push(level),
                        Err(message) => warn(message),
                    }
                }
                "menulabelsm1" => labels[0] = parse_label(value),
                "menulabelsm2" => labels[1] = parse_label(value),
                "lev64norm" => config.full_speed_is_normal = flag(),
                "iconlevels" => match leading_ints(value)[..] {
                    [a, b, c, ..] => icon_levels = Some([a, b, c]),
                    _ => warn("IconLevels needs three temperatures".into()),
                },
                "iconcolorfan" => config.icon_shows_fan = flag(),
                "ignoresensors" => {
                    config.ignored_sensors = value
                        .split(',')
                        .map(|name| name.trim().to_string())
                        .filter(|name| !name.is_empty())
                        .collect();
                }
                "showbiasedtemps" => config.use_offsets = flag(),
                "usetwr" => config.use_twr = flag(),
                "noextsensor" => config.no_ext_sensors = flag(),
                "showall" => config.show_all_sensors = flag(),
                "maxreaderrors" => config.max_read_errors = unsigned().min(1000) as u32,
                "startminimized" => config.start_minimized = flag(),
                "stayontop" => config.stay_on_top = flag(),
                "noballons" => config.balloons = !flag(),
                "log2file" => config.log_to_file = flag(),
                "log2csv" => config.log_to_csv = flag(),
                "fanbeep" => {
                    config.beep = match leading_ints(value)[..] {
                        [freq, duration, ..] if freq > 0 && duration > 0 => {
                            Some((freq as u32, duration.min(2000) as u32))
                        }
                        _ => None,
                    }
                }
                "processpriority" => config.process_priority = int().clamp(0, 5) as u8,
                "secwinuptime" => config.start_delay_uptime_secs = unsigned(),
                "secstartdelay" => config.start_delay_secs = unsigned().min(600),
                _ => {
                    if let Some(i) = sensor_index(&key, "sensorname") {
                        let name: String = value.trim().chars().take(3).collect();
                        config.sensor_names[i] = name.trim_end().into();
                    } else if let Some(i) = sensor_index(&key, "sensoroffset") {
                        config.sensor_offsets[i] = parse_offset(value);
                    } else if let Some(action) = hotkey_action(&key) {
                        config.hotkeys.retain(|h| h.action != action);
                        match parse_hotkey(value) {
                            Some((modifiers, virtual_key)) => config.hotkeys.push(Hotkey {
                                action,
                                modifiers,
                                virtual_key,
                            }),
                            None => warn(format!("Cannot understand hotkey \"{}\"", value.trim())),
                        }
                    }
                }
            }
        }

        let [first, second] = levels;
        if first_temp.is_some_and(|temp| temp >= FAHRENHEIT_THRESHOLD) {
            config.unit = Unit::Fahrenheit;
        }
        let unit = config.unit;
        config.curve_sets_unit = first_temp_is_valid && (!first.is_empty() || second.is_empty());

        let [first_label, second_label] = labels;
        for (name, mut levels) in [(first_label, first), (second_label, second)] {
            if levels.is_empty() {
                continue;
            }
            for level in &mut levels {
                *level = level_to_celsius(*level, unit);
            }
            if !levels.is_sorted_by_key(|l| l.temp) {
                warnings.push(format!("\"{name}\": levels were not in ascending order"));
                levels.sort_by_key(|l| l.temp);
            }
            config.profiles.push(Profile { name, levels });
        }
        // Drop the built-in curve if the file has one of its own.
        if config.profiles.len() > 1 {
            config.profiles.remove(0);
        }

        if let Some(temp) = manual_exit {
            // Like TPFanCtrl2: 80 is the usual value for °C, left in a file with °F.
            config.manual_exit_temp = if temp == 80 {
                temp
            } else {
                unit.to_celsius(temp)
            };
        }
        if let Some(levels) = icon_levels {
            config.icon_levels = levels.map(|t| unit.to_celsius(t));
        }
        for offset in &mut config.sensor_offsets {
            offset.offset = unit.delta_to_celsius(offset.offset);
            offset.except = offset
                .except
                .map(|(min, max)| (unit.to_celsius(min), unit.to_celsius(max)));
        }

        (config, warnings)
    }

    pub fn is_ignored(&self, sensor: usize) -> bool {
        self.ignored_sensors.contains(&self.sensor_names[sensor])
    }
}

/// Existing files are often in a legacy code page. Only labels can contain non-ASCII characters
/// that matter, and Latin-1 covers most of those.
pub fn decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.into(),
        Err(_) => bytes.iter().copied().map(char::from).collect(),
    }
}

/// The key in lower case. `None` for comments and other lines without a value.
pub(crate) fn key_and_value(line: &str) -> Option<(String, &str)> {
    let line = line.trim_start_matches('\u{feff}').trim();
    if line.starts_with(['/', '#', ';']) {
        return None;
    }
    let (key, value) = line.split_once('=')?;
    Some((key.trim().to_ascii_lowercase(), value))
}

/// Reads whitespace-separated integers up to the first thing that is not one, like `sscanf`.
fn leading_ints(value: &str) -> Vec<i32> {
    leading_int_spans(value).into_iter().map(|i| i.1).collect()
}

/// As [`leading_ints`], with the position of each.
pub(crate) fn leading_int_spans(value: &str) -> Vec<(Range<usize>, i32)> {
    let mut ints = vec![];
    let mut rest = value.trim_start();
    loop {
        let sign = usize::from(rest.starts_with(['-', '+']));
        let digits = rest[sign..].bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return ints;
        }
        let start = value.len() - rest.len();
        let (number, tail) = rest.split_at(sign + digits);
        let Ok(number) = number.parse::<i64>() else {
            return ints;
        };
        // Nothing sensible is larger, and calculations with these cannot overflow.
        let number = number.clamp(-1_000_000, 1_000_000) as i32;
        ints.push((start..start + sign + digits, number));
        rest = tail.trim_start();
    }
}

/// Other values set reserved bits, or select a slower speed than the number suggests.
fn parse_fan(fan: i32) -> Result<u8, String> {
    match u8::try_from(fan) {
        Ok(fan @ (0..=7 | FULL_SPEED | BIOS)) => Ok(fan),
        _ => Err(format!("fan level {fan} is not 0-7, 64 or 128")),
    }
}

pub(crate) fn parse_level(value: &str) -> Result<Level, String> {
    let ints = leading_ints(value);
    let [temp, fan, ref rest @ ..] = ints[..] else {
        return Err("a level needs a temperature and a fan level".into());
    };
    let fan = parse_fan(fan)?;
    let hyst = |i: usize| rest.get(i).copied().unwrap_or(0).max(0);
    Ok(Level {
        temp,
        fan,
        hyst_up: hyst(0),
        hyst_down: hyst(1),
    })
}

pub(crate) fn level_to_celsius(level: Level, unit: Unit) -> Level {
    Level {
        temp: unit.to_celsius(level.temp),
        fan: level.fan,
        hyst_up: unit.delta_to_celsius(level.hyst_up),
        hyst_down: unit.delta_to_celsius(level.hyst_down),
    }
}

/// Labels end at the first `/`.
fn parse_label(value: &str) -> String {
    let label = value.split('/').next().unwrap_or_default();
    label.replace('\t', "").trim().to_string()
}

fn parse_offset(value: &str) -> SensorOffset {
    match leading_ints(value)[..] {
        [offset, min, max, ..] if max >= 0 => SensorOffset {
            offset,
            except: Some((min, max)),
        },
        [offset, ..] => SensorOffset {
            offset,
            except: None,
        },
        [] => SensorOffset::default(),
    }
}

fn sensor_index(key: &str, prefix: &str) -> Option<usize> {
    let number: usize = key.strip_prefix(prefix)?.parse().ok()?;
    (1..=SENSOR_COUNT).contains(&number).then(|| number - 1)
}

fn hotkey_action(key: &str) -> Option<HotkeyAction> {
    Some(match key.strip_prefix("hk_")? {
        "bios" => HotkeyAction::Bios,
        "manual" => HotkeyAction::Manual,
        "smart" => HotkeyAction::Smart,
        "sm1" => HotkeyAction::Smart1,
        "sm2" => HotkeyAction::Smart2,
        "tg_bs" => HotkeyAction::ToggleBiosSmart,
        "tg_bm" => HotkeyAction::ToggleBiosManual,
        "tg_ms" => HotkeyAction::ToggleManualSmart,
        "tg_12" => HotkeyAction::ToggleProfiles,
        _ => return None,
    })
}

/// `<modifiers> <key>`, for example `6 S` for Ctrl+Shift+S or `2 F11` for Ctrl+F11.
fn parse_hotkey(value: &str) -> Option<(u32, u32)> {
    let mut parts = value.split_whitespace();
    let modifiers: u32 = parts.next()?.parse().ok()?;
    let key = parts.next()?.to_ascii_uppercase();
    if !(1..=15).contains(&modifiers) {
        return None;
    }
    let function_key = key.strip_prefix('F').and_then(|n| n.parse::<u32>().ok());
    let virtual_key = match (function_key, key.as_bytes()) {
        (Some(n @ 1..=24), _) => 0x70 + n - 1,
        (None, [c]) if c.is_ascii_alphanumeric() => u32::from(*c),
        _ => return None,
    };
    Some((modifiers, virtual_key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// Lines with real keys and values that are more or less wrong.
    fn odd_file() -> impl Strategy<Value = String> {
        let keys = include_str!("../../../TPFanControl.ini")
            .lines()
            .filter_map(|line| line.trim_start_matches('/').split_once('='))
            .map(|(key, _)| key.to_string())
            .collect::<Vec<_>>();
        let value = prop_oneof!["[-0-9 ]{0,30}", "(-?[0-9]{1,3} ){1,4}", ".{0,10}"];
        let line = (prop::sample::select(keys), value).prop_map(|(k, v)| format!("{k}={v}"));
        prop::collection::vec(prop_oneof![9 => line, 1 => ".{0,30}"], 0..40)
            .prop_map(|lines| lines.join("\n"))
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 2000,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn whatever_the_file_the_configuration_is_usable(text in odd_file()) {
            let (config, _) = Config::parse(&text);
            let fan_ok = |fan| matches!(fan, 0..=7 | FULL_SPEED | BIOS);
            prop_assert!(fan_ok(config.manual_level));
            prop_assert!((1..=60).contains(&config.cycle_secs));
            prop_assert!((1..=2).contains(&config.profiles.len()));
            for profile in &config.profiles {
                prop_assert!(!profile.levels.is_empty());
                prop_assert!(profile.levels.is_sorted_by_key(|l| l.temp));
                for level in &profile.levels {
                    prop_assert!(fan_ok(level.fan) && level.hyst_up >= 0 && level.hyst_down >= 0);
                    // None of these overflows.
                    let _ = config.unit.from_celsius(level.temp + level.hyst_up - level.hyst_down);
                }
            }
            for offset in config.sensor_offsets {
                let _ = config.unit.from_celsius(offset.apply(127));
            }
        }
    }

    fn parse(text: &str) -> Config {
        let (config, warnings) = Config::parse(text);
        assert_eq!(warnings, Vec::<String>::new());
        config
    }

    #[test]
    fn empty_file_gives_defaults() {
        assert_eq!(parse(""), Config::default());
    }

    #[test]
    fn shipped_config_is_valid() {
        let config = parse(include_str!("../../../TPFanControl.ini"));
        assert_eq!(config.active, 1, "leaves the fan alone at first");
        assert_eq!(config.profiles.len(), 2);
        assert_eq!(config.unit, Unit::Celsius);
        assert_eq!(config.hotkeys, vec![]);
    }

    #[test]
    fn manual_level_must_be_meaningful() {
        let (config, warnings) = Config::parse("ManFanSpeed=8");
        assert_eq!(config.manual_level, Config::default().manual_level);
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn invalid_levels_still_tell_the_unit() {
        let (config, warnings) = Config::parse("Level=45 9\nLevel=85 7");
        assert_eq!(config.unit, Unit::Celsius);
        assert_eq!(config.profiles[0].levels[0].temp, 85);
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn knows_whether_the_curve_sets_the_unit() {
        for (text, expected) in [
            ("", true),
            ("Level=50 0\nLevel=60 9", true),
            ("Level=\nLevel=50 0", true),
            ("Level=x\nLevel2=50 0", false),
            ("Level2=50 0", false),
            ("Level=45 9\nLevel=85 7", false),
            ("Level=85 9", false),
            ("Level=50 0\nLevel2=50 0", true),
        ] {
            assert_eq!(Config::parse(text).0.curve_sets_unit, expected, "{text:?}");
        }
    }

    #[test]
    fn decodes_legacy_files() {
        assert_eq!(decode(b"K\xFChl"), "Kühl");
        assert_eq!(decode("Kühl".as_bytes()), "Kühl");
    }

    #[test]
    fn default_manual_exit_is_celsius_even_among_fahrenheit() {
        assert_eq!(parse("Level=122 0\nManModeExit=80").manual_exit_temp, 80);
        assert_eq!(parse("Level=122 0\nManModeExit=176").manual_exit_temp, 80);
        assert_eq!(parse("Level=122 0\nManModeExit=158").manual_exit_temp, 70);
    }

    /// Excerpt from the file TPFanCtrl2 2.3.3 ships.
    #[test]
    fn reads_the_original_file() {
        let config = parse(
            "// new:\r\nHotkeys=1\r\nActive=2\r\nManFanSpeed=0\r\n\
             ManModeExit=78 //ManModeExit=172 // with Fahrenheit\r\n\
             StayOnTop=1\r\nNoBallons=1\r\nCycle=5\r\nStartMinimized=1\r\n\
             IconLevels=65 75 80 // Fahrenheit: IconLevels=122 140 158\r\n\
             FanBeep=0 0\r\nMaxReadErrors= 10\r\nIgnoreSensors=no5\r\nSensorName5=no5\r\n\
             //SensorOffset1=20 -1 -1\r\nShowBiasedTemps=1\r\n\
             MenuLabelSM1=Smart Mode 1/ Label for Icon Menu, must be terminated by '/'\r\n\
             Level=50 0 0 0 // Level2=70 0 0 0\r\nLevel=60 1 0 0 // Level2=90 1 0 0\r\n\
             Level=90 7 0 5 // Level2=130 7 0 0\r\nIconColorFan=1\r\nLev64Norm=1\r\n",
        );
        assert_eq!(config.manual_level, 0);
        assert_eq!(config.manual_exit_temp, 78);
        assert_eq!(config.icon_levels, [65, 75, 80]);
        assert_eq!(config.max_read_errors, 10);
        assert_eq!(config.beep, None);
        assert!(!config.balloons);
        assert!(config.is_ignored(4));
        assert!(!config.is_ignored(0));
        assert_eq!(
            config.profiles,
            [Profile {
                name: "Smart Mode 1".into(),
                levels: vec![
                    Level::new(50, 0),
                    Level::new(60, 1),
                    Level {
                        hyst_down: 5,
                        ..Level::new(90, 7)
                    }
                ],
            }]
        );
    }

    #[test]
    fn detects_and_converts_fahrenheit() {
        let config = parse(
            "Level=140 0 0 9\nLevel=176 7\nManModeExit=172\nIconLevels=122 140 158\n\
             SensorOffset1=18 -1 212\n",
        );
        assert_eq!(config.unit, Unit::Fahrenheit);
        assert_eq!(config.profiles[0].levels[0].temp, 60);
        assert_eq!(config.profiles[0].levels[0].hyst_down, 5);
        assert_eq!(config.profiles[0].levels[1].temp, 80);
        assert_eq!(config.manual_exit_temp, 77);
        assert_eq!(config.icon_levels, [50, 60, 70]);
        assert_eq!(config.sensor_offsets[0].offset, 10);
        assert_eq!(config.sensor_offsets[0].except.unwrap().1, 100);
    }

    #[test]
    fn manual_exit_default_does_not_depend_on_the_unit() {
        assert_eq!(parse("Level=140 0").manual_exit_temp, 80);
    }

    #[test]
    fn second_profile() {
        let config = parse("Level=50 0\nLevel2=40 1\nMenuLabelSM2=Quiet/\n");
        assert_eq!(config.profiles[0].name, "Smart 1");
        assert_eq!(config.profiles[1].name, "Quiet");
        assert_eq!(config.profiles[1].levels, [Level::new(40, 1)]);
    }

    #[test]
    fn rejects_dangerous_levels() {
        let (config, warnings) = Config::parse("Level=50 0\nLevel=90 700\nLevel=70\nLevel=80 9\n");
        assert_eq!(config.profiles[0].levels, [Level::new(50, 0)]);
        assert_eq!(warnings.len(), 3);
        assert!(warnings[0].starts_with("Line 2:"), "{warnings:?}");
    }

    #[test]
    fn sorts_levels() {
        let (config, warnings) = Config::parse("Level=70 7\nLevel=50 0\n");
        assert_eq!(config.profiles[0].levels[0].temp, 50);
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn offsets_have_an_exempt_range() {
        let config = parse("SensorOffset2=20 -1 71\nSensorOffset3=5 -1 -1\nSensorOffset4=-3\n");
        let [_, two, three, four, ..] = config.sensor_offsets;
        assert_eq!((two.apply(71), two.apply(72)), (71, 52));
        assert_eq!(three.apply(50), 45);
        assert_eq!(four.apply(50), 53);
        assert_eq!(config.sensor_offsets[0].apply(0), 0);
    }

    #[test]
    fn hotkeys() {
        let config = parse("HK_BIOS=6 B\nHK_Smart=2 F11\nHK_TG_12=3 f\n");
        let keys: Vec<_> = config
            .hotkeys
            .iter()
            .map(|h| (h.action, h.modifiers, h.virtual_key))
            .collect();
        assert_eq!(
            keys,
            [
                (HotkeyAction::Bios, 6, 0x42),
                (HotkeyAction::Smart, 2, 0x7A),
                (HotkeyAction::ToggleProfiles, 3, 0x46),
            ]
        );
        for bad in ["", "6", "0 B", "99 B", "2 F25", "2 ?", "x B"] {
            assert_eq!(parse_hotkey(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn survives_garbage() {
        for text in [
            "=",
            "=5",
            "Level",
            "Level=",
            "Level=-",
            "Cycle=99999999999999",
            "SensorName0=abc",
            "SensorName13=abc",
            "SensorOffset1=",
            "IconLevels=1",
            "\u{feff}Active=1",
            "ü=ß",
            "SensorName1=äöüß",
            "Level=５０ 1",
        ] {
            let _ = Config::parse(text);
        }
        assert_eq!(parse("Cycle=0").cycle_secs, 1);
        assert_eq!(parse("\u{feff}Active=1").active, 1);
    }
}
