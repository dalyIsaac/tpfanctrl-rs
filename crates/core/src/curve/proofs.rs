//! Proofs with [Kani](https://model-checking.github.io/kani/): `cargo kani -p tpfan-core`.

use super::*;

fn any_unit() -> Unit {
    if kani::any() {
        Unit::Celsius
    } else {
        Unit::Fahrenheit
    }
}

fn any_level() -> Level {
    Level {
        temp: kani::any(),
        fan: kani::any(),
        hyst_up: kani::any(),
        hyst_down: kani::any(),
    }
}

/// Also far outside the range that a draft allows.
#[kani::proof]
fn temperatures_are_read_back_exactly() {
    let unit = any_unit();
    let celsius = i32::from(kani::any::<i16>());
    assert_eq!(unit.to_celsius(temp_for_file(unit, celsius)), celsius);
}

#[kani::proof]
fn differences_are_read_back_exactly() {
    let unit = any_unit();
    let celsius = i32::from(kani::any::<i16>());
    let value = delta_for_file(unit, celsius);
    assert_eq!(unit.delta_to_celsius(value), celsius);
    // The parser takes negative ones for zero.
    assert!(celsius < 0 || value >= 0);
}

/// The limits that `unit_error` gives to the user are where the unit changes.
#[kani::proof]
fn the_lowest_temperature_tells_the_unit() {
    let unit = any_unit();
    let celsius = i32::from(kani::any::<i16>());
    let is_fahrenheit = temp_for_file(unit, celsius) >= FAHRENHEIT_THRESHOLD;
    let is_beyond_limit = match unit {
        Unit::Celsius => celsius >= FAHRENHEIT_THRESHOLD,
        Unit::Fahrenheit => celsius < unit.to_celsius(FAHRENHEIT_THRESHOLD),
    };
    assert_eq!(is_beyond_limit, is_fahrenheit != (unit == Unit::Fahrenheit));
}

/// For any three levels in ascending order and any arguments.
#[kani::proof]
#[kani::unwind(5)]
fn set_keeps_the_order() {
    let levels = [any_level(), any_level(), any_level()];
    kani::assume(levels[0].temp < levels[1].temp && levels[1].temp < levels[2].temp);
    let mut draft = Draft {
        profile: 0,
        unit: Unit::Celsius,
        sets_unit: true,
        original: vec![],
        levels: levels.to_vec(),
    };
    let (index, temp, fan) = (kani::any(), kani::any(), kani::any());
    draft.set(index, temp, fan);
    let new = &draft.levels;
    assert_eq!(new.len(), 3);
    assert!(new[0].temp < new[1].temp && new[1].temp < new[2].temp);
    if index < 3 {
        let (old, new) = (levels[index], new[index]);
        assert!(new.temp == old.temp || (MIN_TEMP..=MAX_TEMP).contains(&new.temp));
        assert!(new.fan == old.fan || fan_exists(new.fan));
    }
}

#[kani::proof]
#[kani::unwind(3)]
fn hysteresis_stays_sensible() {
    let level = any_level();
    let mut draft = Draft {
        profile: 0,
        unit: Unit::Celsius,
        sets_unit: true,
        original: vec![],
        levels: vec![level],
    };
    draft.set_hysteresis(kani::any(), kani::any(), kani::any());
    let new = draft.levels[0];
    let sensible = |value| (0..=MAX_HYSTERESIS).contains(&value);
    assert!(new.hyst_up == level.hyst_up || sensible(new.hyst_up));
    assert!(new.hyst_down == level.hyst_down || sensible(new.hyst_down));
    assert!((new.temp, new.fan) == (level.temp, level.fan));
}
