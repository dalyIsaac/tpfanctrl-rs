//! "Smart" mode: picks a fan level from the temperature.
//!
//! The rules are those of TPFanCtrl2, except that a level held back by `hyst_up` does not affect the
//! levels below it. A level is entered as soon as its temperature is reached and
//! left only once the temperature is down to a lower level's threshold, so there is a natural
//! hysteresis of one step even with `hyst_up` and `hyst_down` at zero.

/// Fan level that hands control to the firmware.
pub const BIOS: u8 = tpfan_ec::FAN_BIOS;
/// Fan level that runs the fan unregulated, at full speed.
pub const FULL_SPEED: u8 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Level {
    pub temp: i32,
    pub fan: u8,
    /// Extra degrees required before switching up to this level.
    pub hyst_up: i32,
    /// Extra degrees required below `temp` before switching down to this level.
    pub hyst_down: i32,
}

impl Level {
    pub const fn new(temp: i32, fan: u8) -> Self {
        Self {
            temp,
            fan,
            hyst_up: 0,
            hyst_down: 0,
        }
    }
}

/// Fan register values are flags rather than a scale: 128 is "automatic", not "faster than 64".
pub fn describe_level(fan: u8) -> String {
    match fan {
        f if f & BIOS != 0 => "BIOS".into(),
        0 => "Off".into(),
        f if f & FULL_SPEED != 0 => "Full speed".into(),
        f => format!("Level {f}"),
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Input<'a> {
    pub levels: &'a [Level],
    pub temp: i32,
    /// Current value of the fan register.
    pub current: u8,
    /// Index of the level chosen last, or `None` when smart mode has just been entered.
    pub last: Option<usize>,
    /// Treat [`FULL_SPEED`] as an ordinary level instead of an emergency that ends as soon as
    /// the temperature drops.
    pub full_speed_is_normal: bool,
}

/// Returns the index of the level to switch to, or `None` to stay with the last one. Without a last
/// one there is always a result, unless there are no levels.
pub fn decide(input: &Input) -> Option<usize> {
    let Input {
        levels,
        temp,
        current,
        last,
        full_speed_is_normal,
    } = *input;
    let last = last.filter(|&i| i < levels.len());

    // Without a level of our own to start from, recalculate from the bottom of the table.
    let restart =
        last.is_none() || (current > 7 && !(current == FULL_SPEED && full_speed_is_normal));
    let baseline = if restart { 0 } else { current };

    // A level still held back by its `hyst_up` must not keep us from the ones below it. The one in
    // use is not held back, even if it is recalculated from the bottom.
    let needed = |l: &Level| match last {
        Some(i) if l.fan > baseline && l.fan != current && temp >= levels[i].temp => {
            l.temp + l.hyst_up
        }
        _ => l.temp,
    };
    let up = levels
        .iter()
        .rposition(|l| temp >= needed(l) && l.fan >= baseline);
    let target = match up {
        Some(index) => index,
        None if restart => 0,
        None => {
            let slower = |l: &Level| temp <= l.temp && l.fan < baseline;
            let first = levels.iter().position(slower)?;
            // Of several levels for exactly this temperature, the last one counts, as above.
            levels
                .iter()
                .rposition(|l| temp == l.temp && slower(l))
                .unwrap_or(first)
        }
    };

    let level = levels.get(target)?;
    if level.fan == current && last.is_some() {
        return None;
    }
    if let Some(last) = last {
        let cooling = temp < levels[last].temp;
        if cooling && temp > level.temp - level.hyst_down
            || !cooling && temp < level.temp + level.hyst_up
        {
            return None;
        }
    }
    Some(target)
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::*;

    const LEVELS: [Level; 5] = [
        Level::new(50, 0),
        Level::new(60, 1),
        Level::new(70, 2),
        Level::new(80, 4),
        Level::new(90, 7),
    ];

    /// Follows a series of temperatures and returns the fan level after each.
    fn follow(levels: &[Level], full_speed_is_normal: bool, temps: &[i32]) -> Vec<u8> {
        let mut current = BIOS;
        let mut last = None;
        temps
            .iter()
            .map(|&temp| {
                if let Some(index) = decide(&Input {
                    levels,
                    temp,
                    current,
                    last,
                    full_speed_is_normal,
                }) {
                    current = levels[index].fan;
                    last = Some(index);
                }
                current
            })
            .collect()
    }

    #[test]
    fn enters_the_matching_level_from_bios() {
        assert_eq!(follow(&LEVELS, true, &[40]), [0]);
        assert_eq!(follow(&LEVELS, true, &[65]), [1]);
        assert_eq!(follow(&LEVELS, true, &[95]), [7]);
    }

    #[test]
    fn ramps_up_at_each_threshold() {
        assert_eq!(
            follow(&LEVELS, true, &[59, 60, 69, 70, 80, 90]),
            [0, 1, 1, 2, 4, 7]
        );
    }

    #[test]
    fn can_skip_levels_when_heating_fast() {
        assert_eq!(follow(&LEVELS, true, &[40, 85]), [0, 4]);
    }

    #[test]
    fn steps_down_only_at_the_lower_threshold() {
        assert_eq!(
            follow(&LEVELS, true, &[72, 65, 61, 60, 51, 50]),
            [2, 2, 2, 1, 1, 0]
        );
    }

    #[test]
    fn hyst_up_delays_heating() {
        let mut levels = LEVELS;
        levels[2].hyst_up = 5;
        assert_eq!(follow(&levels, true, &[60, 70, 74, 75]), [1, 1, 1, 2]);
    }

    #[test]
    fn hyst_up_does_not_hold_back_lower_levels() {
        let mut levels = LEVELS;
        levels[3].hyst_up = 8;
        assert_eq!(follow(&levels, true, &[45, 86, 88, 85]), [0, 2, 4, 4]);
    }

    /// Found by the proof `is_never_too_slow`.
    #[test]
    fn last_of_equal_temperatures_counts() {
        let levels = [Level::new(60, 0), Level::new(60, 4), Level::new(80, 7)];
        assert_eq!(follow(&levels, true, &[80, 60, 60, 59]), [7, 4, 4, 0]);
    }

    #[test]
    fn hyst_up_does_not_delay_cooling() {
        let mut levels = [Level::new(50, 0), Level::new(60, 3), Level::new(90, 64)];
        levels[1].hyst_up = 5;
        assert_eq!(follow(&levels, false, &[90, 70, 60, 50]), [64, 64, 3, 0]);
    }

    #[test]
    fn hyst_down_delays_cooling() {
        let mut levels = LEVELS;
        levels[1].hyst_down = 5;
        assert_eq!(follow(&levels, true, &[72, 60, 56, 55]), [2, 2, 2, 1]);
    }

    #[test]
    fn hysteresis_does_not_apply_when_entering_smart_mode() {
        let mut levels = LEVELS;
        levels[0].hyst_down = 30;
        levels[2].hyst_up = 30;
        assert_eq!(follow(&levels, true, &[45]), [0]);
        assert_eq!(follow(&levels, true, &[72]), [2]);
    }

    #[test]
    fn full_speed_as_emergency_ends_immediately() {
        let levels = [Level::new(50, 0), Level::new(60, 3), Level::new(90, 64)];
        assert_eq!(follow(&levels, false, &[70, 90, 85]), [3, 64, 64]);
        assert_eq!(follow(&levels, false, &[70, 90, 60]), [3, 64, 3]);
        assert_eq!(follow(&levels, true, &[70, 90, 85, 60]), [3, 64, 64, 3]);
    }

    #[test]
    fn can_hand_over_to_the_bios_and_back() {
        let levels = [Level::new(50, 0), Level::new(70, 7), Level::new(90, BIOS)];
        assert_eq!(
            follow(&levels, true, &[75, 92, 95, 70, 50]),
            [7, BIOS, BIOS, 7, 0]
        );
    }

    #[test]
    fn never_panics_on_odd_input() {
        let input = |levels, last| Input {
            levels,
            temp: 70,
            current: 3,
            last,
            full_speed_is_normal: true,
        };
        assert_eq!(decide(&input(&[], None)), None);
        assert_eq!(decide(&input(&[], Some(4))), None);
        assert_eq!(decide(&input(&LEVELS, Some(99))), Some(2));
    }

    #[test]
    fn describes_levels() {
        assert_eq!(describe_level(0), "Off");
        assert_eq!(describe_level(7), "Level 7");
        assert_eq!(describe_level(64), "Full speed");
        assert_eq!(describe_level(0x84), "BIOS");
    }
}
