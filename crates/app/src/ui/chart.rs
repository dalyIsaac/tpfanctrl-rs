//! The two charts: temperature over time, and the fan curve.
//!
//! Positions are computed in fractions of the plot area (0-1, y pointing down), separately from
//! painting, so that they can be tested.

use std::collections::VecDeque;

use gpui::{
    Bounds, Hsla, IntoElement, PathBuilder, Pixels, Point, Styled, Window, canvas, fill, point, px,
    size,
};
use tpfan_core::smart::{BIOS, FULL_SPEED, Level};
use tpfan_core::units::Unit;

use super::theme::Theme;

/// Ten minutes at the default interval.
pub const HISTORY: usize = 120;

pub type Fraction = (f32, f32);
/// Lowest and highest temperature of an axis.
pub type Range = (i32, i32);

/// Of the vertical axis of the curve: 0-7, full speed, BIOS.
pub const TOP_STEP: u8 = 9;

#[derive(Default)]
pub struct History {
    temps: VecDeque<i32>,
}

impl History {
    pub fn push(&mut self, temp: i32) {
        if self.temps.len() == HISTORY {
            self.temps.pop_front();
        }
        self.temps.push_back(temp);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.temps.len()
    }

    /// Axis range: round numbers around the data, never so narrow that noise looks dramatic.
    pub fn range(&self) -> (i32, i32) {
        let min = self.temps.iter().min().copied().unwrap_or(40);
        let max = self.temps.iter().max().copied().unwrap_or(80);
        let low = min.div_euclid(10) * 10;
        let high = (max.div_euclid(10) + 1) * 10;
        (low.min(high - 30), high)
    }

    /// The newest reading is always at the right edge.
    pub fn points(&self) -> Vec<Fraction> {
        let (low, high) = self.range();
        let offset = HISTORY - self.temps.len();
        self.temps
            .iter()
            .enumerate()
            .map(|(i, &temp)| {
                let x = (offset + i) as f32 / (HISTORY - 1) as f32;
                (x, 1.0 - (temp - low) as f32 / (high - low) as f32)
            })
            .collect()
    }

    /// The reading nearest to a horizontal position, and how many cycles ago it was.
    pub fn at(&self, x: f32) -> Option<(usize, i32)> {
        let slot = (x.clamp(0.0, 1.0) * (HISTORY - 1) as f32).round() as usize;
        let index = slot.checked_sub(HISTORY - self.temps.len())?;
        Some((self.temps.len() - 1 - index, *self.temps.get(index)?))
    }
}

/// Position of a fan level in the curve, where BIOS mode and full speed are on top.
pub fn fan_step(fan: u8) -> u8 {
    match fan {
        f if f & BIOS != 0 => TOP_STEP,
        FULL_SPEED => 8,
        f => f.min(7),
    }
}

/// The reverse of [`fan_step`].
pub fn step_fan(step: u8) -> u8 {
    match step {
        0..=7 => step,
        8 => FULL_SPEED,
        _ => BIOS,
    }
}

pub fn level_height(fan: u8) -> f32 {
    1.0 - f32::from(fan_step(fan)) / f32::from(TOP_STEP)
}

/// The fan level nearest to a vertical position.
pub fn fan_at(y: f32) -> u8 {
    step_fan(((1.0 - y.clamp(0.0, 1.0)) * f32::from(TOP_STEP)).round() as u8)
}

/// Temperature range of the curve chart.
pub fn curve_range(levels: &[Level]) -> Range {
    let low = levels.first().map_or(40, |l| l.temp) - 10;
    let high = levels.last().map_or(90, |l| l.temp) + 10;
    (low, high.max(low + 20))
}

/// The same for editing: `range`, widened if there would be no space around the steps.
pub fn edit_range(levels: &[Level], (low, high): Range) -> Range {
    let (Some(first), Some(last)) = (levels.first(), levels.last()) else {
        return (low, high);
    };
    (
        low.min((first.temp - 5).div_euclid(10) * 10),
        high.max((last.temp + 14).div_euclid(10) * 10),
    )
}

pub fn curve_x((low, high): Range, temp: i32) -> f32 {
    ((temp - low) as f32 / (high - low) as f32).clamp(0.0, 1.0)
}

/// Round temperatures in the unit of the user, and where they are.
pub fn temp_labels((low, high): Range, unit: Unit) -> Vec<(f32, i32)> {
    let step = match unit {
        Unit::Celsius => 10,
        Unit::Fahrenheit => 20,
    };
    let (first, last) = (unit.from_celsius(low), unit.from_celsius(high));
    let position = |label: i32| match unit {
        Unit::Celsius => label as f32,
        // Not in whole degrees, as the labels would not be evenly spaced.
        Unit::Fahrenheit => (label - 32) as f32 / 1.8,
    };
    (first.div_euclid(step)..=last.div_euclid(step))
        .map(|i| i * step)
        .filter(|label| (first..=last).contains(label))
        .map(|label| {
            let x = (position(label) - low as f32) / (high - low) as f32;
            (x.clamp(0.0, 1.0), label)
        })
        .collect()
}

/// The temperature nearest to a horizontal position.
pub fn temp_at((low, high): Range, x: f32) -> i32 {
    low + (x.clamp(0.0, 1.0) * (high - low) as f32).round() as i32
}

/// Steps, as the fan keeps its level until the next threshold.
pub fn curve_points(levels: &[Level], range: Range) -> Vec<Fraction> {
    let mut points = vec![];
    let Some(first) = levels.first() else {
        return points;
    };
    let mut height = level_height(first.fan);
    points.push((0.0, height));
    for level in levels {
        let x = curve_x(range, level.temp);
        points.push((x, height));
        height = level_height(level.fan);
        points.push((x, height));
    }
    points.push((1.0, height));
    points
}

pub fn place(bounds: Bounds<Pixels>, (x, y): Fraction) -> Point<Pixels> {
    point(
        bounds.left() + bounds.size.width * x,
        bounds.top() + bounds.size.height * y,
    )
}

fn paint_line(bounds: Bounds<Pixels>, points: &[Fraction], color: Hsla, window: &mut Window) {
    let [first, .., last] = points else {
        return;
    };
    let trace = |builder: &mut PathBuilder| {
        for &p in points {
            builder.line_to(place(bounds, p));
        }
    };

    let mut area = PathBuilder::fill();
    area.move_to(place(bounds, (first.0, 1.0)));
    trace(&mut area);
    area.line_to(place(bounds, (last.0, 1.0)));
    area.close();
    if let Ok(path) = area.build() {
        window.paint_path(path, color.opacity(0.1));
    }

    let mut line = PathBuilder::stroke(px(2.0));
    line.move_to(place(bounds, *first));
    trace(&mut line);
    if let Ok(path) = line.build() {
        window.paint_path(path, color);
    }
}

fn paint_grid(bounds: Bounds<Pixels>, rows: usize, color: Hsla, window: &mut Window) {
    for row in 0..=rows {
        let origin = place(bounds, (0.0, row as f32 / rows as f32));
        let line = Bounds::new(origin, size(bounds.size.width, px(1.0)));
        window.paint_quad(fill(line, color));
    }
}

fn paint_dot(bounds: Bounds<Pixels>, at: Fraction, color: Hsla, ring: Hsla, window: &mut Window) {
    let center = place(bounds, at);
    for (radius, color) in [(6.0, ring), (4.0, color)] {
        let radius = px(radius);
        let square = Bounds::new(
            point(center.x - radius, center.y - radius),
            size(radius * 2.0, radius * 2.0),
        );
        window.paint_quad(fill(square, color).corner_radii(radius));
    }
}

fn paint_vertical(bounds: Bounds<Pixels>, x: f32, dashed: bool, color: Hsla, window: &mut Window) {
    let mut line = PathBuilder::stroke(px(1.5));
    if dashed {
        line = line.dash_array(&[px(6.0), px(4.0)]);
    }
    line.move_to(place(bounds, (x, 0.0)));
    line.line_to(place(bounds, (x, 1.0)));
    if let Ok(path) = line.build() {
        window.paint_path(path, color);
    }
}

/// `hover` is the horizontal position of the mouse. `on_layout` receives the plot area, which the
/// caller needs to compute that position.
pub fn history_chart(
    history: &History,
    hover: Option<f32>,
    theme: Theme,
    on_layout: impl FnOnce(Bounds<Pixels>) + 'static,
) -> impl IntoElement {
    let points = history.points();
    let marked = hover
        .and_then(|x| history.at(x))
        .and_then(|(ago, _)| points.get(points.len().checked_sub(ago + 1)?))
        .copied();
    canvas(
        move |bounds, _, _| on_layout(bounds),
        move |bounds, _, window, _| {
            paint_grid(bounds, 3, theme.border, window);
            if let Some((x, _)) = marked {
                paint_vertical(bounds, x, false, theme.muted, window);
            }
            paint_line(bounds, &points, theme.accent, window);
            if let Some(at) = marked.or(points.last().copied()) {
                paint_dot(bounds, at, theme.accent, theme.card, window);
            }
        },
    )
    .size_full()
}

/// `rows` is the number of spaces between grid lines, and `on_paint` can listen to events.
pub fn curve_chart(
    levels: &[Level],
    range: Range,
    temp: Option<i32>,
    rows: usize,
    theme: Theme,
    on_paint: impl FnOnce(Bounds<Pixels>, &mut Window) + 'static,
) -> impl IntoElement {
    let points = curve_points(levels, range);
    let marker = temp.map(|temp| curve_x(range, temp));
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            paint_grid(bounds, rows, theme.border, window);
            if let Some(x) = marker {
                paint_vertical(bounds, x, true, theme.muted, window);
            }
            paint_line(bounds, &points, theme.accent, window);
            on_paint(bounds, window);
        },
    )
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn history(temps: impl IntoIterator<Item = i32>) -> History {
        let mut history = History::default();
        temps.into_iter().for_each(|t| history.push(t));
        history
    }

    #[test]
    fn history_is_bounded() {
        let h = history(0..500);
        assert_eq!(h.len(), HISTORY);
        assert_eq!(h.at(1.0), Some((0, 499)));
        assert_eq!(h.at(0.0), Some((HISTORY - 1, 380)));
    }

    #[test]
    fn newest_reading_is_at_the_right() {
        let points = history([50, 60]).points();
        assert_eq!(points.last().unwrap().0, 1.0);
        assert!(points[0].0 > 0.9);
        assert!(points[1].1 < points[0].1, "hotter is higher");
    }

    #[test]
    fn range_is_round_and_never_narrow() {
        assert_eq!(history([57, 58]).range(), (30, 60));
        assert_eq!(history([41, 93]).range(), (40, 100));
        assert_eq!(history([60]).range(), (40, 70));
        assert_eq!(history([-3, 5]).range(), (-20, 10));
    }

    #[test]
    fn everything_stays_inside_the_plot() {
        for h in [history([]), history([20]), history([0, 127, 60, 60])] {
            for (x, y) in h.points() {
                assert!((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y));
            }
        }
    }

    #[test]
    fn hovering_before_the_first_reading_shows_nothing() {
        let h = history([50, 60]);
        assert_eq!(h.at(0.2), None);
        assert_eq!(h.at(7.0), Some((0, 60)));
        assert_eq!(history([]).at(1.0), None);
    }

    #[test]
    fn curve_is_a_rising_staircase() {
        let levels = [
            Level::new(50, 0),
            Level::new(60, 3),
            Level::new(80, 7),
            Level::new(90, BIOS),
        ];
        let range = curve_range(&levels);
        let points = curve_points(&levels, range);
        assert_eq!(points.first(), Some(&(0.0, 1.0)));
        assert_eq!(points.last(), Some(&(1.0, 0.0)));
        for pair in points.windows(2) {
            assert!(pair[0].0 <= pair[1].0 && pair[0].1 >= pair[1].1);
        }
        assert_eq!(curve_x(range, 0), 0.0);
        assert_eq!(curve_x(range, 70), 0.5);
        assert_eq!(curve_points(&[], (30, 60)), []);
    }

    #[test]
    fn temperature_labels_are_round() {
        let labels = |range, unit| -> Vec<i32> {
            let labels = temp_labels(range, unit).into_iter();
            labels.map(|(_, label)| label).collect()
        };
        let range = (30, 70);
        assert_eq!(labels(range, Unit::Celsius), [30, 40, 50, 60, 70]);
        assert_eq!(labels(range, Unit::Fahrenheit), [100, 120, 140]);
        for (x, label) in temp_labels(range, Unit::Celsius) {
            assert_eq!(x, curve_x(range, label));
        }
        let [(_, _), (x, 120), ..] = temp_labels(range, Unit::Fahrenheit)[..] else {
            panic!("no label for 120 °F");
        };
        assert!((x - 0.472).abs() < 0.001, "{x}: 120 °F are 48.9 °C");
    }

    fn any_range() -> impl Strategy<Value = Range> {
        (-50..100, 20..300).prop_map(|(low, width)| (low, low + width))
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 2000,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        /// Clicking a step without moving the mouse must not change it.
        #[test]
        fn temperatures_survive_the_way_through_the_chart(
            range in any_range(),
            at in 0.0..=1.0,
            left in 0.0f32..2000.0,
            width in 100.0f32..3000.0,
        ) {
            let temp = range.0 + (f64::from(range.1 - range.0) * at) as i32;
            // As pixels in a window, which is how the mouse reports it.
            let pixel = left + curve_x(range, temp) * width;
            prop_assert_eq!(temp_at(range, (pixel - left) / width), temp);
        }

        #[test]
        fn positions_outside_give_the_nearest_value(range in any_range(), x in -5.0f32..5.0) {
            let temp = temp_at(range, x);
            prop_assert!((range.0..=range.1).contains(&temp));
            prop_assert!(x > 0.0 || temp == range.0);
            prop_assert!(x < 1.0 || temp == range.1);
        }

        #[test]
        fn there_is_space_around_the_steps(temp in -20..150, width in 0..100) {
            let levels = [Level::new(temp, 0), Level::new(temp + width, 7)];
            let range = edit_range(&levels, (30, 100));
            prop_assert!(range.0 <= 30 && range.1 >= 100);
            prop_assert!(range.0 + 5 <= temp && temp + width + 5 <= range.1);
            prop_assert_eq!(edit_range(&levels, range), range, "it does not keep growing");
        }
    }

    #[test]
    fn fan_levels_survive_the_way_through_the_chart() {
        let mut last = 2.0;
        for fan in (0..=7).chain([FULL_SPEED, BIOS]) {
            assert_eq!(step_fan(fan_step(fan)), fan);
            assert_eq!(fan_at(level_height(fan)), fan);
            assert!(level_height(fan) < last, "each has a position of its own");
            last = level_height(fan);
        }
        assert_eq!(fan_at(-3.0), BIOS);
        assert_eq!(fan_at(3.0), 0);
        assert_eq!(fan_step(0x84), TOP_STEP);
    }
}
