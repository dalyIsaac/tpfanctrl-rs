//! Temperatures are kept in °C internally and converted only for display and config files.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unit {
    #[default]
    Celsius,
    Fahrenheit,
}

impl Unit {
    pub fn from_celsius(self, celsius: i32) -> i32 {
        match self {
            Unit::Celsius => celsius,
            Unit::Fahrenheit => celsius.saturating_mul(9) / 5 + 32,
        }
    }

    pub fn to_celsius(self, value: i32) -> i32 {
        match self {
            Unit::Celsius => value,
            Unit::Fahrenheit => value.saturating_sub(32).saturating_mul(5) / 9,
        }
    }

    /// Converts a temperature difference, which has no 32° offset.
    pub fn delta_to_celsius(self, value: i32) -> i32 {
        match self {
            Unit::Celsius => value,
            Unit::Fahrenheit => value.saturating_mul(5) / 9,
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Unit::Celsius => "°C",
            Unit::Fahrenheit => "°F",
        }
    }

    pub fn format(self, celsius: i32) -> String {
        format!("{} {}", self.from_celsius(celsius), self.symbol())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn celsius_survives_a_round_trip() {
        for unit in [Unit::Celsius, Unit::Fahrenheit] {
            for temp in -50..200 {
                let back = unit.to_celsius(unit.from_celsius(temp));
                assert!((temp - back).abs() <= 1, "{temp} {back}");
            }
        }
    }

    #[test]
    fn huge_values_do_not_overflow() {
        for value in [i32::MIN, i32::MAX] {
            let _ = Unit::Fahrenheit.format(value);
            let _ = Unit::Fahrenheit.to_celsius(value);
            let _ = Unit::Fahrenheit.delta_to_celsius(value);
        }
    }

    #[test]
    fn converts_both_ways() {
        assert_eq!(Unit::Fahrenheit.from_celsius(60), 140);
        assert_eq!(Unit::Fahrenheit.to_celsius(140), 60);
        assert_eq!(Unit::Fahrenheit.delta_to_celsius(9), 5);
        assert_eq!(Unit::Celsius.to_celsius(60), 60);
        assert_eq!(Unit::Fahrenheit.format(100), "212 °F");
    }
}
