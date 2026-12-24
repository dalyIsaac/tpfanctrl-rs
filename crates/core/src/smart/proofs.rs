//! Proofs with [Kani](https://model-checking.github.io/kani/): `cargo kani -p tpfan-core`.
//!
//! They cover every curve with up to four levels.

use super::*;

const MAX_LEVELS: usize = 4;

/// What `Config` accepts: ascending temperatures, hysteresis not negative, no huge numbers.
fn any_levels() -> [Level; MAX_LEVELS] {
    let levels: [Level; MAX_LEVELS] = std::array::from_fn(|_| {
        let level = Level {
            temp: i32::from(kani::any::<i8>()),
            fan: kani::any(),
            hyst_up: i32::from(kani::any::<u8>() & 0x3F),
            hyst_down: i32::from(kani::any::<u8>() & 0x3F),
        };
        kani::assume(level.fan <= 7 || level.fan == FULL_SPEED || level.fan == BIOS);
        level
    });
    kani::assume(levels.windows(2).all(|pair| pair[0].temp <= pair[1].temp));
    levels
}

fn any_length() -> usize {
    let length = kani::any();
    kani::assume(1 <= length && length <= MAX_LEVELS);
    length
}

#[kani::proof]
#[kani::unwind(6)]
fn always_gives_a_valid_answer() {
    let levels = any_levels();
    let levels = &levels[..any_length()];
    let last = kani::any();
    let index = decide(&Input {
        levels,
        temp: i32::from(kani::any::<i16>()),
        current: kani::any(),
        last,
        full_speed_is_normal: kani::any(),
    });
    match index {
        Some(index) => assert!(index < levels.len()),
        None => assert!(last.is_some_and(|last| last < levels.len())),
    }
}

/// The engine only passes on a `last` that is still what the fan does.
fn any_state(levels: &[Level]) -> (Option<usize>, u8) {
    let last: Option<usize> = kani::any();
    match last {
        Some(index) => {
            kani::assume(index < levels.len());
            (last, levels[index].fan)
        }
        None => (last, kani::any()),
    }
}

/// On a curve that rises with the temperature, the fan is never slower than the curve demands.
#[kani::proof]
#[kani::unwind(6)]
fn is_never_too_slow() {
    let levels = any_levels();
    let levels = &levels[..any_length()];
    kani::assume(levels.iter().all(|level| level.fan <= 7));
    kani::assume(levels.windows(2).all(|pair| pair[0].fan <= pair[1].fan));
    let (last, current) = any_state(levels);
    let temp = i32::from(kani::any::<i16>());
    let decision = decide(&Input {
        levels,
        temp,
        current,
        last,
        full_speed_is_normal: kani::any(),
    });
    let fan = levels[decision.or(last).unwrap()].fan;
    let due: usize = kani::any();
    kani::assume(due < levels.len());
    if temp >= levels[due].temp + levels[due].hyst_up {
        assert!(fan >= levels[due].fan);
    }
}

/// At a constant temperature the fan does not go back and forth.
#[kani::proof]
#[kani::unwind(6)]
fn settles_at_once() {
    let levels = any_levels();
    let levels = &levels[..any_length()];
    kani::assume(levels.iter().all(|level| level.fan <= 7));
    kani::assume(levels.windows(2).all(|pair| pair[0].fan <= pair[1].fan));
    let (last, current) = any_state(levels);
    let mut input = Input {
        levels,
        temp: i32::from(kani::any::<i16>()),
        current,
        last,
        full_speed_is_normal: kani::any(),
    };
    if let Some(index) = decide(&input) {
        input.last = Some(index);
        input.current = levels[index].fan;
        assert!(decide(&input).is_none());
    }
}
