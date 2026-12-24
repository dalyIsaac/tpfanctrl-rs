//! Editing a fan curve: the draft that the window works on, and writing it to `TPFanControl.ini`.

use crate::Config;
use crate::config::{
    FAHRENHEIT_THRESHOLD, decode, key_and_value, leading_int_spans, level_to_celsius, parse_level,
};
use crate::smart::{BIOS, FULL_SPEED, Input, Level, decide};
use crate::units::Unit;

/// More steps than there are fan levels are of little use, and the chart has to stay usable.
pub const MAX_LEVELS: usize = 16;

/// The range of the EC's readings, except that TPFanCtrl2 takes a second curve that starts at 0 for
/// none at all.
pub const MIN_TEMP: i32 = 1;
pub const MAX_TEMP: i32 = 127;

/// More would keep the fan at the wrong speed over most of the usual temperatures.
pub const MAX_HYSTERESIS: i32 = 30;

/// Something about a curve that the user should know.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The curve cannot be saved like this.
    Error(String),
    /// Allowed, but probably a mistake, such as a fan that is off at high temperatures.
    Warning(String),
}

/// A curve that is being edited. All temperatures are in °C, as in [`Config`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    profile: usize,
    unit: Unit,
    /// Whether the lowest temperature decides on the unit of the file.
    sets_unit: bool,
    original: Vec<Level>,
    levels: Vec<Level>,
}

impl Draft {
    /// `None` if there is no such profile.
    pub fn new(config: &Config, profile: usize) -> Option<Self> {
        let levels = config.profiles.get(profile)?.levels.clone();
        Some(Self {
            profile,
            unit: config.unit,
            sets_unit: profile == 0 && config.curve_sets_unit,
            original: levels.clone(),
            levels,
        })
    }

    pub fn profile(&self) -> usize {
        self.profile
    }

    /// The curve as it was when editing began.
    pub fn original(&self) -> &[Level] {
        &self.original
    }

    /// In ascending order of temperature, never empty.
    pub fn levels(&self) -> &[Level] {
        &self.levels
    }

    pub fn is_changed(&self) -> bool {
        self.levels != self.original
    }

    /// Moves a level. The temperature is limited so that it stays between its neighbours. It does
    /// not change if there is no room between them, which only happens with levels from a file that
    /// have equal or excessive temperatures. A fan level that does not exist (other than 0-7, 64,
    /// 128) is ignored. Does nothing if there is no such level.
    pub fn set(&mut self, index: usize, temp: i32, fan: u8) {
        let Some(&old) = self.levels.get(index) else {
            return;
        };
        let min = match index.checked_sub(1) {
            Some(below) => self.levels[below].temp.saturating_add(1).max(MIN_TEMP),
            None => MIN_TEMP,
        };
        let max = match self.levels.get(index + 1) {
            Some(above) => above.temp.saturating_sub(1).min(MAX_TEMP),
            None => MAX_TEMP,
        };
        let level = &mut self.levels[index];
        // Changing only the fan must not move a level from a file that is outside the limits.
        if temp != old.temp && min <= max {
            level.temp = temp.clamp(min, max);
        }
        if fan_exists(fan) {
            level.fan = fan;
        }
    }

    /// Sets `hyst_up` and `hyst_down`, limited to 0 to [`MAX_HYSTERESIS`]. Larger values from a file
    /// stay until they are changed.
    pub fn set_hysteresis(&mut self, index: usize, up: i32, down: i32) {
        let Some(level) = self.levels.get_mut(index) else {
            return;
        };
        if up != level.hyst_up {
            level.hyst_up = up.clamp(0, MAX_HYSTERESIS);
        }
        if down != level.hyst_down {
            level.hyst_down = down.clamp(0, MAX_HYSTERESIS);
        }
    }

    /// Adds a level and returns its index. `None` if there is no room for it. If there is a level at
    /// that temperature, the nearest free one is used. A fan level that does not exist is replaced
    /// by that of the next lower level, so that the curve does not change much.
    pub fn add(&mut self, temp: i32, fan: u8) -> Option<usize> {
        if self.levels.len() >= MAX_LEVELS {
            return None;
        }
        let wanted = temp.clamp(MIN_TEMP, MAX_TEMP);
        let temp = (MIN_TEMP..=MAX_TEMP)
            .filter(|&t| self.levels.iter().all(|l| l.temp != t))
            .min_by_key(|t| t.abs_diff(wanted))?;
        let index = self.levels.partition_point(|l| l.temp < temp);
        let fan = if fan_exists(fan) {
            fan
        } else {
            self.levels.get(index.saturating_sub(1))?.fan
        };
        self.levels.insert(index, Level::new(temp, fan));
        Some(index)
    }

    /// Returns whether the level was removed. The last one cannot be.
    pub fn remove(&mut self, index: usize) -> bool {
        let possible = index < self.levels.len() && self.levels.len() > 1;
        if possible {
            self.levels.remove(index);
        }
        possible
    }

    /// The temperatures at which the fan enters a level: from a lower one while it gets hotter, and
    /// from a higher one while it gets cooler. This holds if the temperature changes gradually.
    ///
    /// `None` if that never happens, as for the first and the last level respectively, or if there
    /// is no single temperature, as in some curves in which the fan gets slower or that use the BIOS.
    pub fn thresholds(
        &self,
        index: usize,
        full_speed_is_normal: bool,
    ) -> (Option<i32>, Option<i32>) {
        let levels = &self.levels;
        let next = |last: Option<usize>, temp| {
            let input = Input {
                levels,
                temp,
                current: last.map_or(BIOS, |i| levels[i].fan),
                last,
                full_speed_is_normal,
            };
            decide(&input).or(last)
        };
        // The rules have exceptions, so try everything that can happen instead of repeating them.
        let temps = MIN_TEMP..=MAX_TEMP;
        let mut states: Vec<_> = temps
            .clone()
            .filter_map(|temp| Some((next(None, temp)?, temp)))
            .collect();
        let mut seen = vec![[false; (MAX_TEMP - MIN_TEMP + 1) as usize]; levels.len()];
        let (mut from_below, mut from_above) = (vec![], vec![]);
        while let Some((last, temp)) = states.pop() {
            if std::mem::replace(&mut seen[last][(temp - MIN_TEMP) as usize], true) {
                continue;
            }
            for temp in temp - 1..=temp + 1 {
                if temps.contains(&temp)
                    && let Some(new) = next(Some(last), temp)
                {
                    if last < index && new >= index {
                        from_below.push((new, temp));
                    } else if last > index && new <= index {
                        from_above.push((new, temp));
                    }
                    states.push((new, temp));
                }
            }
        }
        let unique = |changes: Vec<(usize, i32)>| {
            let &(new, temp) = changes.first()?;
            let same = changes.iter().all(|&change| change == (new, temp));
            (same && new == index).then_some(temp)
        };
        // It must not be possible to get past the threshold without entering the level, as if the
        // fan has the right speed already.
        let is_seen = |last: usize, temp: i32| seen[last][(temp - MIN_TEMP) as usize];
        let heating = unique(from_below)
            .filter(|&t| !(0..index).any(|last| (t..=MAX_TEMP).any(|t| is_seen(last, t))));
        let cooling = unique(from_above).filter(|&t| {
            !(index + 1..levels.len()).any(|last| (MIN_TEMP..=t).any(|t| is_seen(last, t)))
        });
        (heating, cooling)
    }

    /// Errors first.
    pub fn problems(&self) -> Vec<Problem> {
        let mut problems = vec![];
        // A curve that is in the file already can stay there.
        if self.sets_unit && self.is_changed() {
            problems.extend(unit_error(&self.levels, self.unit).map(Problem::Error));
        }
        let warnings = warnings(&self.levels, self.unit);
        problems.extend(warnings.into_iter().map(Problem::Warning));
        problems
    }

    /// Changed, and without errors.
    pub fn can_save(&self) -> bool {
        self.is_changed()
            && !self
                .problems()
                .iter()
                .any(|p| matches!(p, Problem::Error(_)))
    }
}

fn fan_exists(fan: u8) -> bool {
    matches!(fan, 0..=7 | FULL_SPEED | BIOS)
}

/// The temperature from which on the fan should be faster than this. These are rules of thumb that
/// leave ordinary curves alone. Nothing is too hot for level 7 and full speed, as there is little
/// more to be had, nor for the firmware, which knows best.
fn too_hot_for(fan: u8) -> Option<i32> {
    match fan {
        0 => Some(70),
        1..=3 => Some(80),
        4..=6 => Some(90),
        _ => None,
    }
}

fn warnings(levels: &[Level], unit: Unit) -> Vec<String> {
    let mut warnings = vec![];

    // The first is enough: a fan that is too slow there usually still is a few degrees above.
    let slow = levels.iter().enumerate().find_map(|(i, level)| {
        let limit = too_hot_for(level.fan)?;
        // The first level also applies below its temperature.
        let start = if i == 0 { limit } else { level.temp };
        let from = start.max(limit);
        let end = levels[i + 1..]
            .iter()
            .map(|l| l.temp.saturating_add(l.hyst_up))
            .min();
        end.is_none_or(|end| end > from)
            .then_some((level.fan, from))
    });
    if let Some((fan, temp)) = slow {
        let temp = unit.format(temp);
        warnings.push(match fan {
            0 => format!("The fan is off at {temp}."),
            _ => format!("The fan only runs at level {fan} at {temp}."),
        });
    }

    // How fast the fan runs under the firmware's control is not known.
    let known: Vec<_> = levels.iter().filter(|l| l.fan != BIOS).collect();
    for pair in known.windows(2) {
        // 64 is faster than 7, so the numbers can be compared.
        if pair[1].fan < pair[0].fan {
            let temp = unit.format(pair[1].temp);
            // Going up, the engine keeps the faster level.
            warnings.push(format!(
                "The step at {temp} is slower than the one before, so it may be skipped."
            ));
        }
    }

    for same in levels.chunk_by(|a, b| a.temp == b.temp) {
        if same.len() > 1 {
            let temp = unit.format(same[0].temp);
            warnings.push(format!("There is more than one step for {temp}."));
        }
    }
    warnings
}

/// The parser guesses the unit of the whole file from the first temperature of the first curve.
fn unit_error(levels: &[Level], unit: Unit) -> Option<String> {
    let lowest = levels.iter().map(|l| l.temp).min()?;
    let is_fahrenheit = temp_for_file(unit, lowest) >= FAHRENHEIT_THRESHOLD;
    let limit = unit.format(unit.to_celsius(FAHRENHEIT_THRESHOLD));
    match (unit, is_fahrenheit) {
        (Unit::Celsius, true) => Some(format!(
            "The lowest step must be below {limit}. Otherwise, the temperatures in the \
             configuration file would be taken for °F."
        )),
        (Unit::Fahrenheit, false) => Some(format!(
            "The lowest step must be at {limit} or above. Otherwise, the temperatures in the \
             configuration file would be taken for °C."
        )),
        _ => None,
    }
}

/// The number that is read back as exactly this temperature.
fn temp_for_file(unit: Unit, celsius: i32) -> i32 {
    // 79 °F would be the same in °C, but at the start of the file, it would not be taken for °F.
    if unit == Unit::Fahrenheit && celsius == unit.to_celsius(FAHRENHEIT_THRESHOLD) {
        return FAHRENHEIT_THRESHOLD;
    }
    exact(celsius, unit.from_celsius(celsius), |v| unit.to_celsius(v))
}

/// Like [`temp_for_file`], for a temperature difference.
pub fn delta_for_file(unit: Unit, celsius: i32) -> i32 {
    let guess = match unit {
        Unit::Celsius => celsius,
        Unit::Fahrenheit => celsius.saturating_mul(9) / 5,
    };
    exact(celsius, guess, |v| unit.delta_to_celsius(v))
}

/// Conversions round towards zero in both directions, so the exact value may be one further away.
fn exact(wanted: i32, guess: i32, read: impl Fn(i32) -> i32) -> i32 {
    [guess, guess.saturating_add(1), guess.saturating_sub(1)]
        .into_iter()
        .find(|&value| read(value) == wanted)
        .unwrap_or(guess)
}

/// Replaces the curve of one profile in the contents of a configuration file and returns the new
/// contents. Everything else stays as it is, byte for byte.
///
/// Lines of levels that did not change stay, too, and changed ones keep their comments. So do lines
/// that the parser skips because they are invalid: they may be typing errors that the user wants to
/// correct, and the first one can determine the unit.
///
/// Fails if the file no longer contains the curve `original`, or if the result would not be read
/// as the same configuration with the new curve. Only the name may change if that was the built-in
/// curve, since one in the file has the name given there.
pub fn save(
    file: &[u8],
    profile: usize,
    original: &[Level],
    levels: &[Level],
) -> Result<Vec<u8>, String> {
    let text = decode(file);
    let (config, _) = Config::parse(&text);
    if config.profiles.get(profile).map(|p| &p.levels[..]) != Some(original) {
        return Err(
            "The curve in the configuration file is not the one that was edited. \
             Reload the configuration and edit it again."
                .into(),
        );
    }
    if levels == original {
        return Ok(file.to_vec());
    }
    if levels.is_empty() {
        return Err("A curve needs at least one step.".into());
    }
    // The parser finds nothing in such a file, and adding text would make it unreadable.
    if file.contains(&0) {
        return Err("The configuration file seems to be in UTF-16. \
             Save it as UTF-8 with an editor and reload the configuration."
            .into());
    }
    if profile == 0
        && config.curve_sets_unit
        && let Some(error) = unit_error(levels, config.unit)
    {
        return Err(error);
    }

    let is_utf8 = std::str::from_utf8(file).is_ok();
    let curve = CurveInFile::find(&text, profile, config.unit);
    let mut wanted = config;
    wanted.profiles[profile].levels = levels.to_vec();
    // If the lines were not in ascending order or some are invalid, another line may come first, with
    // a temperature that changes the unit, or levels with equal temperatures may change places. Then
    // the lines of the curve have to be sorted.
    for sorted in [false, true] {
        let new_text = curve.replace(levels, is_utf8, sorted);
        let new_file = if is_utf8 {
            new_text.into_bytes()
        } else {
            // It was decoded as Latin-1, and only ASCII has been added.
            new_text.chars().map(|c| c as u8).collect()
        };
        let (new_config, _) = Config::parse(&decode(&new_file));
        if curve.levels.is_empty()
            && let Some(new) = new_config.profiles.get(profile)
        {
            wanted.profiles[profile].name.clone_from(&new.name);
        }
        if new_config == wanted {
            return Ok(new_file);
        }
    }
    Err("This curve cannot be written to the configuration file.".into())
}

/// A file, and where the levels of one profile are in it.
struct CurveInFile<'a> {
    unit: Unit,
    key: &'static str,
    byte_order_mark: &'a str,
    /// Text and line ending.
    lines: Vec<(&'a str, &'a str)>,
    /// Indices of lines and what they say, in ascending order of temperature. Empty for the built-in
    /// curve.
    levels: Vec<(usize, Level)>,
}

impl<'a> CurveInFile<'a> {
    fn find(text: &'a str, profile: usize, unit: Unit) -> Self {
        // It has to stay even if the first line is removed.
        let body = text.strip_prefix('\u{feff}').unwrap_or(text);
        let lines: Vec<_> = body.split_inclusive('\n').map(split_ending).collect();
        let levels_of = |wanted: &str| {
            let mut levels: Vec<_> = lines
                .iter()
                .enumerate()
                .filter_map(|(i, (line, _))| {
                    let (_, value) = key_and_value(line).filter(|(key, _)| key == wanted)?;
                    Some((i, level_to_celsius(parse_level(value).ok()?, unit)))
                })
                .collect();
            levels.sort_by_key(|(_, level)| level.temp);
            levels
        };
        // Profiles without a valid level do not count. If there are none, the built-in curve is
        // used, which a first profile replaces.
        let first = levels_of("level");
        let second = levels_of("level2");
        let (key, levels) = if profile == 1 || first.is_empty() && !second.is_empty() {
            ("Level2", second)
        } else {
            ("Level", first)
        };
        Self {
            unit,
            key,
            byte_order_mark: &text[..text.len() - body.len()],
            lines,
            levels,
        }
    }

    /// The text with other levels, of which there must be at least one, in this curve. If `sorted`,
    /// lines of levels swap places so that they are in ascending order.
    fn replace(&self, levels: &[Level], is_utf8: bool, sorted: bool) -> String {
        // What becomes of each line. New lines are added to one that is there already.
        let mut blocks: Vec<Vec<(String, &str)>> = self
            .lines
            .iter()
            .map(|&(line, ending)| vec![(line.into(), ending)])
            .collect();
        if blocks.is_empty() {
            blocks.push(vec![]);
        }

        let sources = align(&self.levels, levels);
        for (i, &(line, _)) in self.levels.iter().enumerate() {
            let text = &mut blocks[line][0].0;
            if is_utf8 || text.is_ascii() || sources.contains(&Some(i)) {
                blocks[line].clear();
            } else {
                // Without this line, the rest might be valid UTF-8 and have another meaning.
                text.insert_str(0, "//");
            }
        }

        // New lines follow the level below. Those before the first level go to its line.
        let mut block = match sources.iter().flatten().next() {
            Some(&source) => self.levels[source].0,
            None => self.place_for_new_curve(),
        };
        let mut lines_in_order: Vec<_> = self.levels.iter().map(|l| l.0).collect();
        lines_in_order.sort_unstable();
        for (i, (&level, source)) in levels.iter().zip(&sources).enumerate() {
            let text = match source.map(|s| self.levels[s]) {
                Some((line, old)) => {
                    block = line;
                    let rewrite_temp = level.temp != old.temp || sorted && i == 0;
                    self.edit(self.lines[line].0, old, level, rewrite_temp)
                }
                None => {
                    let start = format!("{}=", self.key);
                    self.edit(&start, Level::new(level.temp, level.fan), level, true)
                }
            };
            if sorted && let Some(&line) = lines_in_order.get(i).or(lines_in_order.last()) {
                block = line;
            }
            let ending = self.lines.get(block).map_or("", |line| line.1);
            blocks[block].push((text, ending));
        }

        let default_ending = self.lines.iter().map(|line| line.1).find(|e| !e.is_empty());
        let mut result = self.byte_order_mark.to_string();
        let mut lines = blocks.into_iter().flatten().peekable();
        while let Some((text, ending)) = lines.next() {
            result += &text;
            result += if ending.is_empty() && lines.peek().is_some() {
                // This was the last line.
                default_ending.unwrap_or("\r\n")
            } else {
                ending
            };
        }
        result
    }

    /// Replaces only the numbers in a line that are different, and adds those that are missing.
    fn edit(&self, line: &str, old: Level, new: Level, rewrite_temp: bool) -> String {
        let (start, value) = line.split_at(line.find('=').map_or(0, |i| i + 1));
        let spans = leading_int_spans(value);
        let is_new = spans.is_empty();
        let numbers = [
            rewrite_temp.then(|| temp_for_file(self.unit, new.temp)),
            (is_new || new.fan != old.fan).then(|| new.fan.into()),
            (new.hyst_up != old.hyst_up).then(|| delta_for_file(self.unit, new.hyst_up)),
            (new.hyst_down != old.hyst_down).then(|| delta_for_file(self.unit, new.hyst_down)),
        ];
        let mut result = start.to_string();
        let mut copied = 0;
        for (i, number) in numbers.iter().enumerate() {
            match (spans.get(i), number) {
                (Some((span, _)), None) => {
                    result += &value[copied..span.end];
                    copied = span.end;
                }
                (Some((span, _)), Some(number)) => {
                    result += &value[copied..span.start];
                    // A sign alone may have separated it from the number before it.
                    if result.ends_with(|c: char| c.is_ascii_digit()) {
                        result.push(' ');
                    }
                    result += &number.to_string();
                    copied = span.end;
                }
                (None, _) if numbers[i..].iter().any(Option::is_some) => {
                    if !result.ends_with('=') {
                        result.push(' ');
                    }
                    result += &number.unwrap_or(0).to_string();
                }
                (None, _) => {}
            }
        }
        result + &value[copied..]
    }

    /// Next to invalid levels, or else to the name of the curve, or else at the end.
    fn place_for_new_curve(&self) -> usize {
        let last = |wanted: &str| {
            self.lines
                .iter()
                .rposition(|(line, _)| key_and_value(line).is_some_and(|(key, _)| key == wanted))
        };
        last("level")
            .or_else(|| last("menulabelsm1"))
            .unwrap_or(self.lines.len().saturating_sub(1))
    }
}

/// Splits like [`str::lines`].
fn split_ending(line: &str) -> (&str, &str) {
    let text = line
        .strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line);
    line.split_at(text.len())
}

/// For each new level, the index of the old one whose line it gets. As many as possible get a line
/// that is right already. The others preferably get one with the same temperature or fan level, as
/// its comment probably still fits. There is at least one.
fn align(old: &[(usize, Level)], new: &[Level]) -> Vec<Option<usize>> {
    let score = |old: &Level, new: &Level| {
        if old == new {
            (1, 0)
        } else if old.temp == new.temp || old.fan == new.fan {
            (0, 3)
        } else {
            (0, 1)
        }
    };
    // The best total score for the levels from `i` and `j` on.
    let mut best = vec![vec![(0u32, 0u32); new.len() + 1]; old.len() + 1];
    let with = |i: usize, j: usize, best: &[Vec<(u32, u32)>]| {
        let (equal, similar) = score(&old[i].1, &new[j]);
        let rest = best[i + 1][j + 1];
        (rest.0 + equal, rest.1 + similar)
    };
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            best[i][j] = with(i, j, &best).max(best[i + 1][j]).max(best[i][j + 1]);
        }
    }

    let mut sources = vec![None; new.len()];
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        if best[i][j] == with(i, j, &best) {
            sources[j] = Some(i);
            i += 1;
            j += 1;
        } else if best[i][j] == best[i + 1][j] {
            i += 1;
        } else {
            j += 1;
        }
    }
    sources
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Profile;
    use proptest::prelude::*;

    const SHIPPED: &str = include_str!("../../../TPFanControl.ini");

    fn config(file: &[u8]) -> Config {
        Config::parse(&decode(file)).0
    }

    fn draft(text: &str, profile: usize) -> Draft {
        Draft::new(&config(text.as_bytes()), profile).unwrap()
    }

    fn curve(levels: &[(i32, u8)]) -> Draft {
        let levels = levels.iter().map(|&(t, f)| Level::new(t, f)).collect();
        let mut config = Config::default();
        config.profiles[0].levels = levels;
        Draft::new(&config, 0).unwrap()
    }

    fn temps(draft: &Draft) -> Vec<i32> {
        draft.levels().iter().map(|l| l.temp).collect()
    }

    fn save_draft(file: &[u8], draft: &Draft) -> Result<Vec<u8>, String> {
        save(file, draft.profile(), draft.original(), draft.levels())
    }

    /// Edits a curve of a file and returns the new file.
    #[track_caller]
    fn edited_bytes(file: &[u8], profile: usize, edit: impl Fn(&mut Draft)) -> Vec<u8> {
        let mut draft = Draft::new(&config(file), profile).unwrap();
        edit(&mut draft);
        assert!(draft.can_save(), "{:?}", draft.problems());
        let new = save_draft(file, &draft).unwrap();
        assert_eq!(config(&new).profiles[profile].levels, draft.levels());
        new
    }

    #[track_caller]
    fn edited(text: &str, profile: usize, edit: impl Fn(&mut Draft)) -> String {
        String::from_utf8(edited_bytes(text.as_bytes(), profile, edit)).unwrap()
    }

    // ---- Draft ----

    #[test]
    fn a_new_draft_is_unchanged() {
        let config = config(SHIPPED.as_bytes());
        let draft = Draft::new(&config, 1).unwrap();
        assert_eq!(draft.profile(), 1);
        assert_eq!(draft.levels(), config.profiles[1].levels);
        assert_eq!(draft.original(), draft.levels());
        assert!(!draft.is_changed() && !draft.can_save());
        assert_eq!(Draft::new(&config, 2), None);
        assert_eq!(Draft::new(&config, usize::MAX), None);
    }

    #[test]
    fn thresholds_include_the_hysteresis() {
        let mut draft = curve(&[(50, 0), (60, 3), (80, 7)]);
        draft.set_hysteresis(1, 4, 2);
        assert_eq!(draft.thresholds(0, true), (None, Some(50)));
        assert_eq!(draft.thresholds(1, true), (Some(64), Some(58)));
        assert_eq!(draft.thresholds(2, true), (Some(80), None));
        assert_eq!(draft.thresholds(3, true), (None, None));
        // The level above starts before this one would, and the level below ends it.
        draft.set_hysteresis(1, 25, 10);
        assert_eq!(draft.thresholds(1, true), (None, None));
    }

    /// The fan leaves the BIOS only at exactly the temperature of a level, unless that has a
    /// `hyst_down`: then it skips the level.
    #[test]
    fn thresholds_below_the_bios() {
        let mut draft = curve(&[(50, 0), (70, 7), (90, BIOS)]);
        assert_eq!(draft.thresholds(1, true), (Some(70), Some(70)));
        assert_eq!(draft.thresholds(2, true), (Some(90), None));
        draft.set_hysteresis(1, 0, 5);
        assert_eq!(draft.thresholds(1, true), (Some(70), None));
    }

    /// Checks what `thresholds` promises for a temperature that changes by up to one degree at a
    /// time, starting anywhere.
    fn check_thresholds(draft: &Draft, normal: bool, start: i32, steps: &[i32]) {
        let levels = draft.levels();
        let thresholds: Vec<_> = (0..levels.len())
            .map(|i| draft.thresholds(i, normal))
            .collect();
        let mut temp = start;
        let mut last = None;
        for step in [0].iter().chain(steps) {
            temp = (temp + step).clamp(MIN_TEMP, MAX_TEMP);
            let decision = decide(&Input {
                levels,
                temp,
                current: last.map_or(BIOS, |i: usize| levels[i].fan),
                last,
                full_speed_is_normal: normal,
            });
            let new = decision.or(last).unwrap();
            if let Some(last) = last {
                for (i, &(heating, cooling)) in thresholds.iter().enumerate() {
                    // The fan enters a level exactly where that was said.
                    if last < i && heating.is_some() {
                        assert_eq!(
                            new >= i,
                            heating == Some(temp),
                            "{i} at {temp}, from {last}"
                        );
                        assert!(new <= i || heating != Some(temp));
                    }
                    if last > i && cooling.is_some() {
                        assert_eq!(
                            new <= i,
                            cooling == Some(temp),
                            "{i} at {temp}, from {last}"
                        );
                        assert!(new >= i || cooling != Some(temp));
                    }
                }
            }
            last = Some(new);
        }
    }

    fn any_curve() -> impl Strategy<Value = Draft> {
        let fan = prop::sample::select(vec![0, 1, 2, 3, 5, 7, FULL_SPEED, BIOS]);
        let hyst = || prop_oneof![2 => Just(0), 1 => 0..12];
        let level = (30..70, fan, hyst(), hyst());
        (prop::collection::vec(level, 1..6), any::<bool>()).prop_map(|(levels, sorted)| {
            let mut levels: Vec<_> = levels
                .into_iter()
                .map(|(temp, fan, hyst_up, hyst_down)| Level {
                    temp,
                    fan,
                    hyst_up,
                    hyst_down,
                })
                .collect();
            levels.sort_by_key(|l| l.temp);
            if sorted {
                let mut fans: Vec<_> = levels.iter().map(|l| l.fan).collect();
                fans.sort_unstable();
                for (level, fan) in levels.iter_mut().zip(fans) {
                    level.fan = fan;
                }
            }
            let mut config = Config::default();
            config.profiles[0].levels = levels;
            Draft::new(&config, 0).unwrap()
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 1000,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn thresholds_are_what_the_fan_does(
            draft in any_curve(),
            normal in any::<bool>(),
            start in 20..90,
            // Longer ways in one direction, so that it gets somewhere.
            ways in prop::collection::vec((-1..=1, 1usize..50), 1..12),
        ) {
            let steps: Vec<_> = ways
                .into_iter()
                .flat_map(|(step, count)| std::iter::repeat_n(step, count))
                .collect();
            check_thresholds(&draft, normal, start, &steps);
        }

        /// For ordinary curves there is an answer, and it is the obvious one.
        #[test]
        fn thresholds_of_ordinary_curves(
            distances in prop::collection::vec((9..15, 0..5, 0..4), 2..8),
        ) {
            let mut config = Config::default();
            let mut temp = 0;
            let levels: Vec<_> = distances
                .into_iter()
                .zip(0..)
                .map(|((distance, hyst_up, hyst_down), fan)| {
                    temp += distance;
                    Level { temp, fan, hyst_up, hyst_down }
                })
                .collect();
            config.profiles[0].levels = levels.clone();
            let draft = Draft::new(&config, 0).unwrap();
            for (i, level) in levels.iter().enumerate() {
                let heating = (i > 0).then_some(level.temp + level.hyst_up);
                let cooling = (i + 1 < levels.len()).then_some(level.temp - level.hyst_down);
                prop_assert_eq!(draft.thresholds(i, true), (heating, cooling));
            }
        }
    }

    #[test]
    fn a_draft_that_is_changed_back_is_unchanged() {
        let mut draft = curve(&[(50, 0), (60, 7)]);
        draft.set(0, 51, 0);
        assert!(draft.is_changed() && draft.can_save());
        draft.set(0, 50, 0);
        assert!(!draft.is_changed() && !draft.can_save());
    }

    #[test]
    fn levels_stay_between_their_neighbours() {
        let mut draft = curve(&[(50, 0), (60, 3), (70, 7)]);
        draft.set(1, 10, 4);
        assert_eq!(draft.levels()[1], Level::new(51, 4));
        draft.set(1, i32::MAX, 4);
        assert_eq!(temps(&draft), [50, 69, 70]);
        draft.set(0, i32::MIN, 0);
        draft.set(2, i32::MAX, 7);
        assert_eq!(temps(&draft), [1, 69, 127]);
        let before = draft.clone();
        draft.set(3, 80, 7);
        draft.set(usize::MAX, 80, 7);
        assert_eq!(draft, before);
    }

    #[test]
    fn fan_levels_that_do_not_exist_are_ignored() {
        let mut draft = curve(&[(50, 0), (60, 3)]);
        for fan in [8, 63, 65, 127, 129, 255] {
            draft.set(1, 61, fan);
            assert_eq!(draft.levels()[1], Level::new(61, 3));
        }
        for fan in [0, 7, FULL_SPEED, BIOS] {
            draft.set(1, 61, fan);
            assert_eq!(draft.levels()[1].fan, fan);
        }
    }

    #[test]
    fn odd_temperatures_from_a_file_can_be_corrected() {
        let mut draft = curve(&[(-5, 0), (60, 1), (60, 2), (60, 3), (150, 7), (160, 64)]);
        draft.problems();
        // Only the fan changes.
        for (i, temp) in [-5, 60, 60, 60, 150, 160].into_iter().enumerate() {
            draft.set(i, temp, 7);
        }
        assert_eq!(temps(&draft), [-5, 60, 60, 60, 150, 160]);
        // There is no room for these two.
        draft.set(2, 62, 7);
        draft.set(5, 100, 7);
        assert_eq!(temps(&draft), [-5, 60, 60, 60, 150, 160]);
        draft.set(0, -10, 7);
        draft.set(1, 90, 7);
        draft.set(3, 0, 7);
        draft.set(4, 151, 7);
        assert_eq!(temps(&draft), [1, 59, 60, 61, 127, 160]);
    }

    /// TPFanCtrl2 would ignore a second curve that starts there.
    #[test]
    fn zero_degrees_only_stay_if_they_are_in_the_file() {
        let text = "Level=0 1\nLevel=60 7\nLevel2=0 1\nLevel2=60 7\n";
        let new = edited(text, 1, |d| d.set(0, 0, 2));
        assert_eq!(new, text.replace("Level2=0 1", "Level2=0 2"));
        let new = edited(text, 1, |d| d.set(1, 61, 7));
        assert_eq!(new, text.replace("Level2=60 7", "Level2=61 7"));
        let new = edited(text, 1, |d| {
            d.set(0, 5, 1);
            d.set(0, 0, 1);
        });
        assert_eq!(new, text.replace("Level2=0 1", "Level2=1 1"));
        let mut draft = curve(&[(50, 0)]);
        draft.add(0, 0);
        assert_eq!(temps(&draft), [1, 50]);
    }

    #[test]
    fn huge_temperatures_do_not_overflow() {
        let levels = [(i32::MIN, 0), (i32::MIN, 1), (i32::MAX, 2), (i32::MAX, 3)];
        for index in 0..levels.len() {
            let mut draft = curve(&levels);
            draft.set_hysteresis(index, i32::MAX, i32::MAX);
            draft.set(index, 50, 7);
            assert!(draft.levels().is_sorted_by_key(|l| l.temp));
            draft.problems();
        }
    }

    #[test]
    fn hysteresis_is_limited() {
        let mut draft = draft("Level=50 0 40 3\nLevel=60 7", 0);
        draft.set_hysteresis(0, 40, i32::MIN);
        let hysteresis = |d: &Draft| (d.levels()[0].hyst_up, d.levels()[0].hyst_down);
        assert_eq!(hysteresis(&draft), (40, 0));
        draft.set_hysteresis(0, i32::MAX, 4);
        assert_eq!(hysteresis(&draft), (30, 4));
        let before = draft.clone();
        draft.set_hysteresis(2, 1, 1);
        assert_eq!(draft, before);
    }

    #[test]
    fn adds_at_the_nearest_free_temperature() {
        let mut draft = curve(&[(50, 0), (60, 3), (61, 4), (127, 7)]);
        assert_eq!(draft.add(55, 1), Some(1));
        assert_eq!(draft.add(60, 3), Some(2));
        assert_eq!(draft.add(i32::MAX, 5), Some(5));
        assert_eq!(draft.add(i32::MIN, 0), Some(0));
        assert_eq!(temps(&draft), [1, 50, 55, 59, 60, 61, 126, 127]);
    }

    #[test]
    fn adds_with_the_fan_level_below_instead_of_an_invalid_one() {
        let mut draft = curve(&[(50, 2), (60, 3)]);
        assert_eq!(draft.add(55, 9), Some(1));
        assert_eq!(draft.levels()[1].fan, 2);
        assert_eq!(draft.add(40, 9), Some(0));
        assert_eq!(draft.levels()[0].fan, 2);
    }

    #[test]
    fn the_number_of_levels_is_limited() {
        let mut draft = curve(&[(50, 0)]);
        for i in 1..MAX_LEVELS {
            assert_eq!(draft.add(50 + i as i32, 7), Some(i));
        }
        assert_eq!(draft.add(100, 7), None);
        for _ in 1..MAX_LEVELS {
            assert!(!draft.remove(draft.levels().len()));
            assert!(draft.remove(0));
        }
        assert!(!draft.remove(0));
        assert_eq!(temps(&draft), [65]);

        let many: Vec<_> = (0..40).map(|i| (i, 7)).collect();
        let mut draft = curve(&many);
        assert_eq!(draft.add(100, 7), None);
        assert!(draft.remove(3));
    }

    // ---- Problems ----

    #[track_caller]
    fn check_warnings(levels: &[(i32, u8)], expected: &[&str]) {
        let expected: Vec<_> = expected
            .iter()
            .map(|&w| Problem::Warning(w.into()))
            .collect();
        assert_eq!(curve(levels).problems(), expected);
    }

    #[test]
    fn usual_curves_give_no_warnings() {
        for profile in [0, 1] {
            assert_eq!(draft(SHIPPED, profile).problems(), []);
        }
        assert_eq!(draft("", 0).problems(), []);
        check_warnings(&[(50, 0), (70, 1), (80, 4), (90, 7), (95, 64)], &[]);
        check_warnings(&[(50, 0), (70, BIOS)], &[]);
        check_warnings(&[(50, BIOS)], &[]);
    }

    #[test]
    fn warns_about_a_fan_that_is_too_slow() {
        check_warnings(&[(50, 0), (71, 7)], &["The fan is off at 70 °C."]);
        check_warnings(&[(90, 0)], &["The fan is off at 70 °C."]);
        let level_3 = "The fan only runs at level 3 at 80 °C.";
        check_warnings(&[(50, 0), (60, 3), (81, 7)], &[level_3]);
        check_warnings(
            &[(50, 1), (72, 3), (85, 5)],
            &["The fan only runs at level 3 at 80 °C."],
        );
        check_warnings(&[(50, 6)], &["The fan only runs at level 6 at 90 °C."]);
        check_warnings(
            &[(50, 4), (85, 3), (86, 7)],
            &[
                "The fan only runs at level 3 at 85 °C.",
                "The step at 85 °C is slower than the one before, so it may be skipped.",
            ],
        );
    }

    #[test]
    fn hysteresis_counts_for_warnings() {
        let mut draft = curve(&[(50, 0), (65, 7)]);
        draft.set_hysteresis(1, 5, 0);
        assert_eq!(draft.problems(), []);
        draft.set_hysteresis(1, 6, 0);
        assert_eq!(draft.problems().len(), 1);

        // A higher level can be reached before a lower one.
        let mut draft = curve(&[(50, 0), (65, 3), (68, 7)]);
        draft.set_hysteresis(1, 10, 0);
        assert_eq!(draft.problems(), []);
    }

    #[test]
    fn warns_about_a_fan_that_gets_slower() {
        check_warnings(
            &[(50, 3), (60, 2), (70, 7)],
            &["The step at 60 °C is slower than the one before, so it may be skipped."],
        );
        check_warnings(
            &[(50, 64), (60, 7)],
            &["The step at 60 °C is slower than the one before, so it may be skipped."],
        );
        check_warnings(&[(50, 7), (60, 64)], &[]);
        check_warnings(&[(50, 0), (60, 7), (70, 7)], &[]);
        check_warnings(&[(50, BIOS), (60, 7)], &[]);
        check_warnings(
            &[(50, 7), (60, BIOS), (70, 6), (80, 7)],
            &["The step at 70 °C is slower than the one before, so it may be skipped."],
        );
    }

    #[test]
    fn warns_about_equal_temperatures() {
        check_warnings(
            &[(50, 0), (60, 1), (60, 2), (60, 3), (70, 7)],
            &["There is more than one step for 60 °C."],
        );
    }

    #[test]
    fn problems_use_the_unit_of_the_file() {
        let mut draft = draft("Level=122 0\nLevel=176 7", 0);
        assert_eq!(
            draft.problems(),
            [Problem::Warning("The fan is off at 158 °F.".into())]
        );
        draft.set(0, 25, 0);
        let problems = draft.problems();
        assert!(!draft.can_save());
        assert!(
            matches!(&problems[0], Problem::Error(e) if e.contains("at 78 °F or above")),
            "{problems:?}"
        );
        assert!(matches!(problems[1], Problem::Warning(_)));
        draft.set(0, 26, 0);
        assert!(draft.can_save());
    }

    // ---- Saving ----

    #[test]
    fn saves_only_what_was_changed() {
        // The file in the repository has the line endings that Git gives it.
        let unix = SHIPPED.replace("\r\n", "\n");
        for end in ["\n", "\r\n"] {
            let shipped = &unix.replace('\n', end);
            let new = edited(shipped, 0, |d| d.set(1, 58, 2));
            assert_eq!(new, shipped.replace("Level=60 1", "Level=58 2"));
            let new = edited(shipped, 1, |d| {
                d.remove(0);
                d.add(75, 64);
            });
            let expected = shipped
                .replace(&format!("Level2=40 0{end}"), "")
                .replace("Level2=70 7", &format!("Level2=70 7{end}Level2=75 64"));
            assert_eq!(new, expected);
        }
    }

    #[test]
    fn keeps_spacing_and_comments() {
        let text = "\tLEVEL = 50  0 // quiet\r\n; x\nlevel=60\t3 1 2/loud\r\n\r\n Level2=1 1";
        assert_eq!(
            edited(text, 0, |d| {
                d.set(0, 50, 1);
                d.set(1, 65, 3);
                d.set_hysteresis(1, 1, 0);
            }),
            "\tLEVEL = 50  1 // quiet\r\n; x\nlevel=65\t3 1 0/loud\r\n\r\n Level2=1 1"
        );
    }

    #[test]
    fn adds_missing_numbers_before_the_comment() {
        let with = |line: &str, up, down| edited(line, 0, |d| d.set_hysteresis(0, up, down));
        assert_eq!(with("Level=50 0 // c", 0, 5), "Level=50 0 0 5 // c");
        assert_eq!(with("Level=50 0 // c", 3, 0), "Level=50 0 3 // c");
        assert_eq!(with("Level=50 0 2//c", 2, 5), "Level=50 0 2 5//c");
        // The numbers are separated by signs only, and what follows is too long for a number.
        assert_eq!(with("Level=50+0+1+2", 3, 4), "Level=50+0 3 4");
        assert_eq!(
            with("Level=50 0 99999999999999999999", 3, 4),
            "Level=50 0 3 4 99999999999999999999"
        );
    }

    #[test]
    fn comments_stay_with_their_levels() {
        let text = "Level=50 0 // a\nLevel=60 1 // b\nLevel=70 2 // c\nLevel=80 7 // d\n";
        assert_eq!(
            edited(text, 0, |d| {
                d.remove(1);
                d.set(1, 72, 2);
            }),
            "Level=50 0 // a\nLevel=72 2 // c\nLevel=80 7 // d\n"
        );
        assert_eq!(
            edited(text, 0, |d| {
                d.set(3, 85, 7);
                d.add(65, 4);
                d.add(40, 0);
            }),
            "Level=40 0\nLevel=50 0 // a\nLevel=60 1 // b\nLevel=65 4\n\
             Level=70 2 // c\nLevel=85 7 // d\n"
        );
    }

    #[test]
    fn line_endings() {
        for ending in ["\n", "\r\n"] {
            let file = |lines: &[&str]| lines.join(ending);
            let old = file(&["Cycle=5", "Level=50 0"]);
            assert_eq!(
                edited(&old, 0, |d| {
                    d.add(60, 3);
                    d.add(70, 7);
                }),
                file(&["Cycle=5", "Level=50 0", "Level=60 3", "Level=70 7"])
            );
            assert_eq!(
                edited(&old, 0, |d| {
                    d.add(40, 0);
                }),
                file(&["Cycle=5", "Level=40 0", "Level=50 0"])
            );
        }
        // New lines are like the ones next to them.
        assert_eq!(
            edited("Level=50 0\r\nLevel=60 1\nLevel=70 7", 0, |d| {
                d.add(55, 0);
                d.add(65, 1);
            }),
            "Level=50 0\r\nLevel=55 0\r\nLevel=60 1\nLevel=65 1\nLevel=70 7"
        );
    }

    #[test]
    fn keeps_the_byte_order_mark() {
        assert_eq!(
            edited("\u{feff}Level=50 0\nLevel=60 7\n", 0, |d| {
                d.remove(0);
            }),
            "\u{feff}Level=60 7\n"
        );
        assert_eq!(
            edited("\u{feff}Level=50 0\n", 0, |d| {
                d.add(40, 0);
            }),
            "\u{feff}Level=40 0\nLevel=50 0\n"
        );
        assert_eq!(
            edited("\u{feff}", 0, |d| d.set(0, 49, 0)).find('L'),
            Some(3)
        );
    }

    #[test]
    fn keeps_legacy_encodings() {
        let file = b"MenuLabelSM1=K\xFChl/\nLevel=50 0 // \xE4\nLevel=60 7\n";
        assert_eq!(
            edited_bytes(file, 0, |d| d.set(0, 51, 0)),
            b"MenuLabelSM1=K\xFChl/\nLevel=51 0 // \xE4\nLevel=60 7\n"
        );
    }

    /// Without the invalid UTF-8 in the removed line, the label would be read differently.
    #[test]
    fn removing_a_line_does_not_change_the_encoding() {
        let file = b"MenuLabelSM1=K\xC3\xBChl\nLevel=50 0 // \xE4\nLevel=60 7\n";
        assert_eq!(
            edited_bytes(file, 0, |d| {
                d.remove(0);
            }),
            b"MenuLabelSM1=K\xC3\xBChl\n//Level=50 0 // \xE4\nLevel=60 7\n"
        );
    }

    #[test]
    fn utf_16_is_refused() {
        let file: Vec<u8> = "Level=50 0\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut draft = Draft::new(&config(&file), 0).unwrap();
        assert_eq!(save_draft(&file, &draft).unwrap(), file);
        draft.set(0, 49, 0);
        assert!(save_draft(&file, &draft).unwrap_err().contains("UTF-16"));
    }

    #[test]
    fn replaces_the_built_in_curve() {
        let edit = |d: &mut Draft| {
            while d.levels().len() > 2 {
                d.remove(1);
            }
            d.set_hysteresis(1, 0, 4);
        };
        let lines = "Level=50 0\r\nLevel=70 128 0 4";
        assert_eq!(edited("", 0, edit), lines);
        assert_eq!(edited("Cycle=5", 0, edit), format!("Cycle=5\r\n{lines}"));
        assert_eq!(
            edited("Cycle=5\r\n", 0, edit),
            format!("Cycle=5\r\n{lines}\r\n")
        );
        assert_eq!(
            edited("MenuLabelSM1=x\r\n\r\nCycle=5\r\n", 0, edit),
            format!("MenuLabelSM1=x\r\n{lines}\r\n\r\nCycle=5\r\n")
        );
        // An invalid level gives the unit.
        assert_eq!(
            edited("Level=85 9\nCycle=5\n", 0, edit),
            "Level=85 9\nLevel=122 0\nLevel=158 128 0 8\nCycle=5\n"
        );
    }

    #[test]
    fn a_file_with_only_the_second_curve() {
        let text = "Level=abc\nLevel=45 9\nLevel2=50 0\nLevel2=60 7\n";
        assert_eq!(
            edited(text, 0, |d| d.set(1, 61, 7)),
            text.replace("60 7", "61 7")
        );
        // It does not set the unit.
        assert_eq!(edited("Level2=50 7", 0, |d| d.set(0, 90, 7)), "Level2=90 7");
    }

    #[test]
    fn invalid_levels_stay() {
        let text = "Level=50 0\nLevel=55 9\nLevel=60\nLevel=70 7\n";
        assert_eq!(
            edited(text, 0, |d| d.set(1, 71, 7)),
            text.replace("70 7", "71 7")
        );
    }

    #[test]
    fn an_edit_does_not_change_the_unit() {
        let check = |text: &str, limit: i32, wrong: i32| {
            let mut draft = draft(text, 0);
            draft.remove(0);
            draft.set(0, wrong, 7);
            assert!(!draft.can_save());
            let Problem::Error(message) = draft.problems().remove(0) else {
                panic!("not an error");
            };
            assert_eq!(save_draft(text.as_bytes(), &draft), Err(message));
            draft.set(0, limit, 7);
            assert!(draft.can_save());
            save_draft(text.as_bytes(), &draft).unwrap()
        };
        let new = check("Level=50 0\nLevel=60 7\nManModeExit=90", 79, 80);
        assert_eq!(new, b"Level=79 7\nManModeExit=90");
        let new = check("Level=122 0\nLevel=140 7\nManModeExit=90", 26, 25);
        assert_eq!(new, b"Level=80 7\nManModeExit=90");
        // The second curve has no influence.
        let text = "Level=50 0\nLevel2=50 7";
        assert_eq!(
            edited(text, 1, |d| d.set(0, 90, 7)),
            "Level=50 0\nLevel2=90 7"
        );
    }

    /// These would change the unit if every line stayed in its place.
    #[test]
    fn lines_are_sorted_if_needed() {
        assert_eq!(
            edited("Level=70 7\nLevel=50 0 // low", 0, |d| d.set(1, 85, 7)),
            "Level=50 0 // low\nLevel=85 7"
        );
        assert_eq!(
            edited("Level=50 0\nLevel=85 9\nLevel=60 7\n", 0, |d| {
                d.remove(0);
            }),
            "Level=60 7\nLevel=85 9\n"
        );
        // 79 °F is 26 °C as well, but not in the first line.
        assert_eq!(
            edited("Level=140 7\nLevel=79 0\nLevel=122 3\n", 0, |d| {
                d.remove(2);
            }),
            "Level=80 0\nLevel=122 3\n"
        );
        // Otherwise, the order stays.
        assert_eq!(
            edited("Level=70 7\nLevel=50 0\n", 0, |d| d.set(1, 75, 7)),
            "Level=75 7\nLevel=50 0\n"
        );
    }

    /// The later one counts, so they must not change places.
    #[test]
    fn equal_temperatures_keep_their_order() {
        assert_eq!(
            edited("Level=70 3\nLevel=60 1\nLevel=70 3\nLevel=70 4\n", 0, |d| {
                d.set(1, 70, 4);
                d.set(3, 70, 3);
            }),
            "Level=60 1\nLevel=70 4\nLevel=70 3\nLevel=70 3\n"
        );
    }

    #[test]
    fn fahrenheit_is_read_back_exactly() {
        for celsius in 26..=MAX_TEMP {
            for delta in 0..=MAX_HYSTERESIS {
                let new = edited("Level=122 3", 0, |d| {
                    d.set(0, celsius, 7);
                    d.set_hysteresis(0, delta, delta);
                });
                let level = config(new.as_bytes()).profiles[0].levels[0];
                assert_eq!((level.temp, level.hyst_down), (celsius, delta), "{new}");
            }
        }
        // Numbers that did not change stay, even if they are not the ones that would be written.
        assert_eq!(
            edited("Level=143 3 4", 0, |d| d.set(0, 61, 7)),
            "Level=143 7 4"
        );
    }

    #[test]
    fn a_changed_file_is_refused() {
        let mut draft = draft("Level=50 0\nLevel=60 7", 0);
        for unchanged in [true, false] {
            for file in ["Level=50 0\nLevel=61 7", "", "Level=50 0"] {
                let error = save_draft(file.as_bytes(), &draft).unwrap_err();
                assert!(error.contains("Reload"), "{error}");
            }
            if unchanged {
                draft.set(0, 40, 0);
            }
        }
        // Other changes do not matter.
        assert_eq!(
            save_draft(b"Level=60 7\n#\nLevel=50 0", &draft).unwrap(),
            b"Level=60 7\n#\nLevel=40 0"
        );
        assert!(save(b"", 1, &[], &[]).is_err());
    }

    #[test]
    fn curves_that_cannot_be_read_back_are_refused() {
        let file = b"Level=50 0\nLevel=60 7";
        let old = &config(file).profiles[0].levels;
        for wrong in [
            &[][..],
            &[Level::new(60, 0), Level::new(50, 7)],
            &[Level::new(50, 9)],
            &[Level::new(50, 0), Level::new(i32::MAX, 7)],
            &[Level::new(i32::MIN, 0)],
            &[Level {
                hyst_up: -1,
                ..Level::new(50, 0)
            }],
            &[Level {
                hyst_down: i32::MIN,
                ..Level::new(50, 0)
            }],
        ] {
            assert!(save(file, 0, old, wrong).is_err(), "{wrong:?}");
        }
    }

    // ---- Properties ----

    #[derive(Clone, Debug)]
    enum Edit {
        Set(usize, i32, u8),
        SetFan(usize, u8),
        SetHysteresis(usize, i32, i32),
        Add(i32, u8),
        Remove(usize),
    }

    fn apply(draft: &mut Draft, edit: &Edit) {
        match *edit {
            Edit::Set(i, temp, fan) => draft.set(i, temp, fan),
            Edit::SetFan(i, fan) => {
                let temp = draft.levels().get(i).map_or(0, |l| l.temp);
                draft.set(i, temp, fan);
            }
            Edit::SetHysteresis(i, up, down) => draft.set_hysteresis(i, up, down),
            Edit::Add(temp, fan) => {
                let before = draft.levels().to_vec();
                match draft.add(temp, fan) {
                    Some(index) => {
                        let mut after = draft.levels().to_vec();
                        after.remove(index);
                        assert_eq!(after, before);
                    }
                    None => {
                        assert!(before.len() >= MAX_LEVELS);
                        assert_eq!(draft.levels(), before);
                    }
                }
            }
            Edit::Remove(i) => {
                let len = draft.levels().len();
                let removed = draft.remove(i);
                assert_eq!(removed, i < len && len > 1);
                assert_eq!(draft.levels().len(), len - usize::from(removed));
            }
        }
    }

    fn edit() -> impl Strategy<Value = Edit> {
        let index = || prop_oneof![20 => 0..5usize, 1 => any::<usize>()];
        let number = || prop_oneof![20 => 20..100, 2 => -5..140, 1 => any::<i32>()];
        let small = || prop_oneof![10 => 0..12, 1 => any::<i32>()];
        let fan =
            || prop_oneof![6 => 0..=7u8, 1 => Just(FULL_SPEED), 1 => Just(BIOS), 1 => any::<u8>()];
        prop_oneof![
            4 => (index(), number(), fan()).prop_map(|(i, t, f)| Edit::Set(i, t, f)),
            2 => (index(), fan()).prop_map(|(i, f)| Edit::SetFan(i, f)),
            2 => (index(), small(), small()).prop_map(|(i, u, d)| Edit::SetHysteresis(i, u, d)),
            2 => (number(), fan()).prop_map(|(t, f)| Edit::Add(t, f)),
            4 => index().prop_map(Edit::Remove),
        ]
    }

    /// A `Level` line, mostly valid and often with something unusual.
    fn level_line() -> impl Strategy<Value = Vec<u8>> {
        let key = prop::sample::select(vec!["Level", "Level", "Level2", "LEVEL ", "\tlevel2"]);
        let fan = prop::sample::select(vec!["0", "1", "3", "7", "64", "128", "+5", "07", "9", ""]);
        let space = || prop::sample::select(vec![" ", " ", " ", "\t", "  ", "+", " -"]);
        let temp =
            prop_oneof![4 => 60..62, 8 => 40..79, 3 => 70..100, 5 => 80..200, 1 => any::<i32>()];
        let hysteresis = prop_oneof![
            3 => Just(String::new()),
            2 => (space(), 0..20).prop_map(|(s, a)| format!("{s}{a}")),
            2 => (space(), 0..20, space(), 0..20).prop_map(|(s, a, t, b)| format!("{s}{a}{t}{b}")),
        ];
        let end = prop::sample::select(vec![
            &b""[..],
            b"",
            b"",
            b" // Level=1 2",
            b"/x",
            b" \xE4",
            b" \xC3\xA4",
            b" x",
            b" ",
            b" 99999999999999999999",
            b" 1 2 3 4",
        ]);
        (
            key,
            prop::sample::select(vec!["=", "= "]),
            temp,
            space(),
            fan,
            hysteresis,
            end,
        )
            .prop_map(|(key, equals, temp, space, fan, hysteresis, end)| {
                let mut line = format!("{key}{equals}{temp}{space}{fan}{hysteresis}").into_bytes();
                line.extend(end);
                line
            })
    }

    fn other_line() -> impl Strategy<Value = Vec<u8>> {
        let line = prop::sample::select(vec![
            &b""[..],
            b"// Level=50 0",
            b"# x",
            b"; \xFC",
            b"// \xC3\xBC",
            b"Level",
            b"Level3=1 2",
            b"MenuLabelSM1=K\xC3\xBChl/ x",
            b"MenuLabelSM1=Quiet",
            b"MenuLabelSM2=K\xFChl/",
            b"ManModeExit=90",
            b"ManModeExit=80",
            b"IconLevels=60 70 90",
            b"SensorOffset1=9 1 90",
            b"Cycle=3",
            b"\xEF\xBB\xBFLevel=70 3",
            b"Level=x",
            b"Level=60",
        ]);
        // No NUL, which would not be saved.
        let garbage = prop::collection::vec(1..=255u8, 0..12);
        prop_oneof![12 => line.prop_map(<[u8]>::to_vec), 1 => garbage]
    }

    fn file() -> impl Strategy<Value = Vec<u8>> {
        let ending = prop::sample::select(vec![&b"\r\n"[..], b"\n"]);
        let line = prop_oneof![2 => level_line(), 1 => other_line()];
        let ascending: BoxedStrategy<Vec<Vec<u8>>> = (any::<bool>(), 1..6i32)
            .prop_flat_map(|(fahrenheit, n)| {
                let start = if fahrenheit { 80..140 } else { 30..75 };
                prop::collection::vec((level_line(), other_line()), n as usize)
                    .prop_flat_map(move |other| (Just(other), start.clone()))
            })
            .prop_map(|(other, start)| {
                let mut lines = vec![];
                for (i, (level, other)) in other.into_iter().enumerate() {
                    let i = i as i32;
                    lines.push(format!("Level={} {i} // {i}", start + 9 * i).into_bytes());
                    lines.push(other);
                    if i % 2 == 1 {
                        lines.push(level);
                    }
                }
                lines
            })
            .boxed();
        let lines = prop_oneof![prop::collection::vec(line, 0..12), ascending];
        (
            lines,
            prop::collection::vec(ending, 25),
            any::<bool>(),
            0..4,
        )
            .prop_map(|(lines, endings, terminated, bom)| {
                let mut file = if bom == 0 {
                    b"\xEF\xBB\xBF".to_vec()
                } else {
                    vec![]
                };
                let count = lines.len();
                for (i, (line, ending)) in lines.into_iter().zip(endings).enumerate() {
                    file.extend(line);
                    if terminated || i + 1 < count {
                        file.extend(ending);
                    }
                }
                file
            })
    }

    /// The lines of a file, and whether each is a valid level of
    /// the curve.
    fn lines(file: &[u8], key: &str) -> Vec<(Vec<u8>, bool)> {
        let legacy = std::str::from_utf8(file).is_err();
        file.split_inclusive(|&b| b == b'\n')
            .map(|line| {
                let text: String = if legacy {
                    line.iter().map(|&b| char::from(b)).collect()
                } else {
                    String::from_utf8(line.to_vec()).unwrap()
                };
                let is_level = key_and_value(&text)
                    .is_some_and(|(k, value)| k == key && parse_level(value).is_ok());
                (line.to_vec(), is_level)
            })
            .collect()
    }

    fn check_save(file: &[u8], profile: usize, edits: &[Edit]) -> Result<(), TestCaseError> {
        let old = config(file);
        let Some(mut draft) = Draft::new(&old, profile) else {
            return Ok(());
        };
        prop_assert_eq!(save_draft(file, &draft), Ok(file.to_vec()));
        for edit in edits {
            apply(&mut draft, edit);
        }
        let new_file = save_draft(file, &draft);
        if !draft.is_changed() {
            prop_assert_eq!(new_file, Ok(file.to_vec()));
            return Ok(());
        }
        prop_assert!(
            new_file.is_ok() == draft.can_save(),
            "{:?} {}",
            new_file,
            file.escape_ascii()
        );
        let Ok(new_file) = new_file else {
            return Ok(());
        };

        let has = |key| lines(file, key).iter().any(|line| line.1);
        let built_in = !has("level") && !has("level2");
        let key = if profile == 1 || !has("level") && has("level2") {
            "level2"
        } else {
            "level"
        };
        let mut wanted = old.clone();
        wanted.profiles[profile].levels = draft.levels().to_vec();
        let new = config(&new_file);
        if built_in {
            wanted.profiles[0].name.clone_from(&new.profiles[0].name);
        }
        prop_assert_eq!(&new, &wanted);

        // Other lines are the same. A line that was the last may have got a line ending.
        let mut bom = file.len() - file.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(file).len();
        prop_assert_eq!(&file[..bom], &new_file[..bom]);
        if std::str::from_utf8(file).is_err() {
            // Not a byte order mark, but the start of the first line.
            bom = 0;
        }
        let (before, after) = (lines(&file[bom..], key), lines(&new_file[bom..], key));
        // Removed lines that are not UTF-8 are commented out.
        let was_level = |line: &[u8]| {
            !line.is_ascii()
                && line.strip_prefix(b"//").is_some_and(|line| {
                    let line = line.trim_ascii_end();
                    before.iter().any(|b| b.1 && b.0.trim_ascii_end() == line)
                })
        };
        let others = |lines: &[(Vec<u8>, bool)]| -> Vec<Vec<u8>> {
            let others = lines.iter().filter(|line| !line.1 && !was_level(&line.0));
            others.map(|line| line.0.clone()).collect()
        };
        let (others_before, others_after) = (others(&before), others(&after));
        prop_assert_eq!(others_before.len(), others_after.len());
        for (i, (a, b)) in others_before.iter().zip(&others_after).enumerate() {
            let got_ending = i + 1 == others_before.len()
                && !a.ends_with(b"\n")
                && matches!(b.strip_prefix(&a[..]), Some(b"\n" | b"\r\n"));
            prop_assert!(a == b || got_ending, "{:?} {:?}", a, b);
        }

        // So are the lines of levels that are still there. Only the lowest may have to change.
        for (line, _) in before.iter().filter(|line| line.1) {
            let text: String = line.iter().map(|&b| char::from(b)).collect();
            let level = parse_level(text.split_once('=').unwrap().1).unwrap();
            let level = level_to_celsius(level, old.unit);
            if draft.levels()[1..].contains(&level)
                && draft.original().iter().filter(|l| **l == level).count() == 1
            {
                let line = line.trim_ascii_end();
                prop_assert!(after.iter().any(|a| a.0.trim_ascii_end() == line));
            }
        }
        Ok(())
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 2000,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn edits_keep_the_curve_valid(
            levels in prop::collection::btree_map(1..=127, 0..=7u8, 1..20),
            edits in prop::collection::vec(edit(), 1..30),
        ) {
            let mut draft = curve(&levels.into_iter().collect::<Vec<_>>());
            for edit in edits {
                apply(&mut draft, &edit);
                let levels = draft.levels();
                prop_assert!(!levels.is_empty());
                prop_assert!(levels.is_sorted_by(|a, b| a.temp < b.temp), "{:?}", levels);
                for level in levels {
                    prop_assert!((MIN_TEMP..=MAX_TEMP).contains(&level.temp));
                    prop_assert!((0..=MAX_HYSTERESIS).contains(&level.hyst_up));
                    prop_assert!((0..=MAX_HYSTERESIS).contains(&level.hyst_down));
                    prop_assert!(fan_exists(level.fan));
                }
                draft.problems();
            }
        }

        /// The fields of `Config` are public, so there could be anything.
        #[test]
        fn nothing_panics_whatever_the_levels(
            levels in prop::collection::vec((any::<i32>(), any::<u8>(), any::<i32>(), any::<i32>()), 0..5),
            fahrenheit: bool,
            edits in prop::collection::vec(edit(), 0..10),
            file in file(),
        ) {
            let levels: Vec<_> = levels
                .into_iter()
                .map(|(temp, fan, hyst_up, hyst_down)| Level { temp, fan, hyst_up, hyst_down })
                .collect();
            let config = Config {
                profiles: vec![Profile { name: String::new(), levels: levels.clone() }],
                unit: if fahrenheit { Unit::Fahrenheit } else { Unit::Celsius },
                ..Config::default()
            };
            let mut draft = Draft::new(&config, 0).unwrap();
            for edit in edits {
                match edit {
                    Edit::Add(temp, fan) => drop(draft.add(temp, fan)),
                    Edit::Remove(i) => drop(draft.remove(i)),
                    edit => apply(&mut draft, &edit),
                }
                draft.problems();
            }
            let original = &super::tests::config(&file).profiles[0].levels;
            let _ = save(&file, 0, original, &levels);
        }

        #[test]
        fn saving_changes_only_the_curve(
            file in file(),
            profile in prop_oneof![3 => Just(0usize), 1 => Just(1)],
            edits in prop::collection::vec(edit(), 0..6),
        ) {
            check_save(&file, profile, &edits).map_err(|e| TestCaseError::fail(format!("{e} {} {edits:?}", file.escape_ascii())))?;
        }
    }
}
