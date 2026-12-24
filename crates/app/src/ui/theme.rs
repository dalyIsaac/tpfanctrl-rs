use gpui::{Hsla, WindowAppearance, rgb};

/// Colours by role. Chart and status colours are from a palette checked for contrast and
/// colour-blind safety on these backgrounds.
#[derive(Clone, Copy)]
pub struct Theme {
    pub background: Hsla,
    pub card: Hsla,
    pub border: Hsla,
    pub hover: Hsla,
    pub track: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub on_accent: Hsla,
    pub warning: Hsla,
    pub serious: Hsla,
    pub critical: Hsla,
}

impl Theme {
    pub fn new(appearance: WindowAppearance) -> Self {
        let c = |hex| Hsla::from(rgb(hex));
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self {
                background: c(0x101011),
                card: c(0x191919),
                border: c(0x2c2c2e),
                hover: c(0x2a2a2c),
                track: c(0x2c2c2e),
                text: c(0xefefef),
                muted: c(0x9c9c9c),
                accent: c(0x257de0),
                on_accent: c(0xffffff),
                warning: c(0xfbb315),
                serious: c(0xf18a59),
                critical: c(0xdc3c3d),
            },
            _ => Self {
                background: c(0xf4f4f5),
                card: c(0xffffff),
                border: c(0xe2e2e5),
                hover: c(0xececee),
                track: c(0xe8e8ea),
                text: c(0x191919),
                muted: c(0x666666),
                accent: c(0x257de0),
                on_accent: c(0xffffff),
                warning: c(0xfbb315),
                serious: c(0xf18a59),
                critical: c(0xdc3c3d),
            },
        }
    }

    /// Colour for a temperature, by the same thresholds as the tray icon.
    pub fn temperature(&self, temp: i32, levels: [i32; 3]) -> Hsla {
        match levels.iter().filter(|&&level| temp >= level).count() {
            0 => self.accent,
            1 => self.warning,
            2 => self.serious,
            _ => self.critical,
        }
    }
}
