//! Rows for `TPFanControl_csv.txt`, in the format of TPFanCtrl2.

use crate::{Config, Snapshot};

pub const FILE_NAME: &str = "TPFanControl_csv.txt";
/// The previous run's file.
pub const LAST_FILE_NAME: &str = "TPFanControl_last_csv.txt";

pub fn header(config: &Config) -> String {
    format!("time;{};rpm;fan;switch;", config.sensor_names.join(";"))
}

pub fn row(time: &str, snapshot: &Snapshot) -> String {
    let unit = snapshot.unit;
    let mut row = format!("{time}; ");
    for sensor in &snapshot.sensors {
        let temp = sensor.temp.map_or(0, |t| unit.from_celsius(t));
        row += &format!("{temp}; ");
    }
    let [fan1, fan2] = snapshot.rpm;
    let max = snapshot.max_temp.map_or(0, |t| unit.from_celsius(t));
    row + &format!("{fan1}/{fan2}; {}; {max}; ", snapshot.fan_ctrl)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SensorReading, engine::Snapshot};

    #[test]
    fn rows_match_the_header() {
        let config = Config::default();
        let snapshot = Snapshot {
            sensors: (0..12)
                .map(|i| SensorReading {
                    name: String::new(),
                    register: 0,
                    temp: (i == 0).then_some(55),
                    ignored: false,
                })
                .collect(),
            rpm: [3000, 2900],
            fan_ctrl: 3,
            max_temp: Some(55),
            ..Snapshot::default()
        };
        let row = row("12:00:00", &snapshot);
        assert_eq!(
            row,
            "12:00:00; 55; 0; 0; 0; 0; 0; 0; 0; 0; 0; 0; 0; 3000/2900; 3; 55; "
        );
        assert_eq!(
            row.matches(';').count(),
            header(&config).matches(';').count()
        );
    }
}
