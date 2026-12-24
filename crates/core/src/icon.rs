//! Tray icon colours and pixels.

use crate::{Config, Mode, Snapshot};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb(pub u8, pub u8, pub u8);

const WHITE: Rgb = Rgb(255, 255, 255);
const BLACK: Rgb = Rgb(24, 24, 27);

/// Background and text colour. Same meaning as in TPFanCtrl2: grey in BIOS mode, then blue,
/// yellow, orange and red by temperature; with `IconColorFan=1`, green while the fan runs.
pub fn colors(snapshot: &Snapshot, config: &Config) -> (Rgb, Rgb) {
    if snapshot.fault.is_some() {
        return (Rgb(220, 38, 38), WHITE);
    }
    let krpm = snapshot.rpm[0] / 1000;
    if config.icon_shows_fan && krpm > 0 {
        return match krpm {
            1 => (Rgb(134, 239, 172), BLACK),
            2 => (Rgb(74, 222, 128), BLACK),
            3 => (Rgb(34, 197, 94), BLACK),
            4 => (Rgb(21, 128, 61), WHITE),
            _ => (Rgb(20, 83, 45), WHITE),
        };
    }
    if snapshot.mode == Mode::Bios || snapshot.held {
        return (Rgb(82, 82, 91), WHITE);
    }
    let temp = snapshot.max_temp.unwrap_or(0);
    match config.icon_levels.iter().filter(|&&l| temp >= l).count() {
        0 => (Rgb(37, 99, 235), WHITE),
        1 => (Rgb(250, 204, 21), BLACK),
        2 => (Rgb(249, 115, 22), BLACK),
        _ => (Rgb(220, 38, 38), WHITE),
    }
}

/// Text for the icon: the temperature, or a dash before the first reading.
pub fn text(snapshot: &Snapshot) -> String {
    match snapshot.max_temp {
        Some(temp) => snapshot.unit.from_celsius(temp).to_string(),
        None => "–".into(),
    }
}

/// Draws a rounded square with text on it. `coverage` is the text's anti-aliasing mask, one byte
/// per pixel. Returns top-down BGRA with straight alpha.
pub fn compose(size: usize, coverage: &[u8], background: Rgb, foreground: Rgb) -> Vec<u8> {
    assert_eq!(coverage.len(), size * size);
    let mix = |b: u8, f: u8, t: u8| {
        let t = u32::from(t);
        ((u32::from(b) * (255 - t) + u32::from(f) * t + 127) / 255) as u8
    };
    let mut pixels = Vec::with_capacity(size * size * 4);
    for (i, &text) in coverage.iter().enumerate() {
        let alpha = corner_coverage(size, i % size, i / size);
        pixels.extend([
            mix(background.2, foreground.2, text),
            mix(background.1, foreground.1, text),
            mix(background.0, foreground.0, text),
            alpha,
        ]);
    }
    pixels
}

/// How much of a pixel lies within the rounded square, 0-255.
fn corner_coverage(size: usize, x: usize, y: usize) -> u8 {
    let size = size as f32;
    let radius = size * 0.2;
    // Distance from the centre of the nearest corner circle.
    let axis = |v: usize| {
        let v = v as f32 + 0.5;
        (radius - v).max(v - (size - radius)).max(0.0)
    };
    let distance = axis(x).hypot(axis(y));
    ((radius + 0.5 - distance).clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(mode: Mode, temp: i32) -> Snapshot {
        Snapshot {
            mode,
            max_temp: Some(temp),
            ..Snapshot::default()
        }
    }

    #[test]
    fn color_follows_temperature() {
        let config = Config::default(); // 50, 55, 60
        let color = |temp| colors(&snapshot(Mode::Smart, temp), &config).0;
        let all = [color(49), color(50), color(55), color(60)];
        for (i, c) in all.iter().enumerate() {
            assert!(!all[..i].contains(c), "colours must differ");
        }
        assert_eq!(color(60), color(100));
    }

    #[test]
    fn bios_mode_is_grey_and_faults_are_red() {
        let config = Config::default();
        let mut s = snapshot(Mode::Bios, 90);
        assert_eq!(colors(&s, &config).0, Rgb(82, 82, 91));
        s.fault = Some("x".into());
        assert_eq!(colors(&s, &config).0, Rgb(220, 38, 38));
    }

    #[test]
    fn fan_colors_are_optional() {
        let mut config = Config::default();
        let mut s = snapshot(Mode::Smart, 40);
        s.rpm = [3200, 0];
        assert_eq!(colors(&s, &config).0, Rgb(37, 99, 235));
        config.icon_shows_fan = true;
        assert_eq!(colors(&s, &config).0, Rgb(34, 197, 94));
    }

    #[test]
    fn text_uses_the_configured_unit() {
        let mut s = snapshot(Mode::Smart, 60);
        assert_eq!(text(&s), "60");
        s.unit = crate::units::Unit::Fahrenheit;
        assert_eq!(text(&s), "140");
        s.max_temp = None;
        assert_eq!(text(&s), "–");
    }

    #[test]
    fn composes_pixels() {
        for size in [16, 20, 24, 32] {
            let mut coverage = vec![0; size * size];
            let center = size / 2 * size + size / 2;
            coverage[center] = 255;
            let pixels = compose(size, &coverage, Rgb(1, 2, 3), Rgb(9, 8, 7));
            let pixel = |i: usize| &pixels[i * 4..][..4];
            assert_eq!(pixels.len(), size * size * 4);
            assert_eq!(pixel(center), [7, 8, 9, 255]);
            assert_eq!(pixel(center + 1), [3, 2, 1, 255]);
            assert!(pixel(0)[3] < 128, "corners are rounded");
            assert_eq!(pixel(size / 2)[3], 255, "edges are not");
        }
    }
}
