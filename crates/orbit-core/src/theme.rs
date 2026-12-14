//! Pure space theme types, presets, and color math (zero GPUI dependency).

use std::sync::atomic::{AtomicBool, Ordering};

static DARK_MODE: AtomicBool = AtomicBool::new(true);

/// Updates the shared appearance flag. Returns `true` if the value changed.
pub fn set_dark(dark: bool) -> bool {
    DARK_MODE.swap(dark, Ordering::Relaxed) != dark
}

pub fn is_dark() -> bool {
    DARK_MODE.load(Ordering::Relaxed)
}

/// A space's colors, as Arc has them: one to three colors picked on a pad
/// of hues, how strongly they show, and whether a fine grain lies over them.
/// The same theme is deep in dark mode and pale in light mode.
#[derive(Clone, PartialEq)]
pub struct SpaceTheme {
    /// One to three colors, the first leading.
    pub colors: Vec<ThemeColor>,
    /// From 0, nearly neutral, to 1, as vivid as the colors go.
    pub intensity: f32,
    pub grain: bool,
}

/// A color on the theme pad: a hue, and how saturated it is.
#[derive(Clone, Copy, PartialEq)]
pub struct ThemeColor {
    /// In degrees.
    pub hue: f32,
    /// From 0 to 1.
    pub saturation: f32,
}

pub const MAX_THEME_COLORS: usize = 3;

const fn color(hue: f32, saturation: f32) -> ThemeColor {
    ThemeColor { hue, saturation }
}

/// Ready-made themes. A space's theme used to be an index into a list of
/// themes; those indices now pick the preset of the same name.
pub fn theme_presets() -> Vec<SpaceTheme> {
    let preset = |colors: &[ThemeColor], intensity: f32| SpaceTheme {
        colors: colors.to_vec(),
        intensity,
        grain: false,
    };
    vec![
        // Graphite
        preset(&[color(232., 0.08)], 0.5),
        // Indigo
        preset(&[color(228., 0.62), color(256., 0.55)], 0.6),
        // Violet
        preset(&[color(268., 0.58), color(304., 0.5)], 0.6),
        // Rose
        preset(&[color(338., 0.66), color(356., 0.6)], 0.6),
        // Sunset
        preset(&[color(22., 0.82), color(340., 0.7)], 0.65),
        // Amber
        preset(&[color(44., 0.82), color(24., 0.75)], 0.6),
        // Forest
        preset(&[color(140., 0.5), color(172., 0.45)], 0.55),
        // Ocean
        preset(&[color(196., 0.72), color(222., 0.62)], 0.6),
        // Dusk
        preset(
            &[color(256., 0.52), color(204., 0.56), color(322., 0.46)],
            0.6,
        ),
        // Aurora
        preset(
            &[color(160., 0.62), color(206., 0.6), color(272., 0.5)],
            0.6,
        ),
    ]
}

/// The preset at `index`, falling back to the first for a bad saved index.
pub fn theme_preset(index: usize) -> SpaceTheme {
    let mut presets = theme_presets();
    if index < presets.len() {
        presets.swap_remove(index)
    } else {
        presets.swap_remove(0)
    }
}

impl SpaceTheme {
    /// One of the theme's colors as the window shows it, `depth` from 0 at
    /// the light end of the gradient to 1 at the deep end; below 0 is a glow
    /// lighter still.
    pub fn shade(&self, index: usize, depth: f32) -> u32 {
        let color = self.colors[index.min(self.colors.len() - 1)];
        let vivid = self.intensity.clamp(0., 1.);
        if is_dark() {
            // Deep colors need more saturation than pale ones to read as a
            // color rather than a muddy grey-brown.
            let saturation = (color.saturation * (0.5 + 0.7 * vivid)).min(1.);
            let lightness = (0.12 + 0.12 * vivid) * (1. - 0.4 * depth);
            hsl(color.hue, saturation, lightness)
        } else {
            let saturation = color.saturation * (0.4 + 0.6 * vivid);
            let lightness = 0.94 - 0.15 * vivid - 0.05 * depth;
            hsl(color.hue, saturation, lightness)
        }
    }

    /// The colors the gradient runs between, top left and bottom right.
    pub fn tint(&self) -> (u32, u32) {
        match self.colors.len() {
            1 => (self.shade(0, 0.), self.shade(0, 1.)),
            _ => (self.shade(0, 0.2), self.shade(1, 0.8)),
        }
    }

    /// The space's own color, bright enough to stand out on its tint.
    pub fn accent(&self) -> u32 {
        let color = self.colors[0];
        let saturation = (color.saturation * 1.3).min(0.9);
        if is_dark() {
            hsl(color.hue, saturation, 0.72)
        } else {
            hsl(color.hue, saturation, 0.46)
        }
    }

    /// The space's own color as a readable highlight for carets, selections,
    /// and highlighted rows in the current appearance mode. A space with next
    /// to no color stays neutral (near-white in dark mode, dark slate in light
    /// mode) with only as much of its hue as it has, so a grey space never
    /// develops an unintended tint.
    pub fn glow(&self) -> u32 {
        self.glow_for_mode(is_dark())
    }

    /// Mode-explicit version of [`Self::glow`].
    pub fn glow_for_mode(&self, dark: bool) -> u32 {
        let color = self.colors[0];
        if color.saturation < 0.2 {
            let lightness = if dark { 0.9 } else { 0.28 };
            return hsl(color.hue, color.saturation.min(0.08), lightness);
        }
        let lightness = if dark { 0.62 } else { 0.44 };
        hsl(color.hue, (color.saturation * 1.3).min(0.92), lightness)
    }

    /// A theme color as the pad shows it: bright, whatever the mode.
    pub fn display(color: ThemeColor) -> u32 {
        hsl(color.hue, color.saturation * 0.9, 0.62)
    }
}

/// An RGB color from hue (degrees), saturation and lightness (0 to 1).
pub fn hsl(hue: f32, saturation: f32, lightness: f32) -> u32 {
    let c = (1. - (2. * lightness - 1.).abs()) * saturation;
    let h = hue.rem_euclid(360.) / 60.;
    let x = c * (1. - (h % 2. - 1.).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.),
        1 => (x, c, 0.),
        2 => (0., c, x),
        3 => (0., x, c),
        4 => (x, 0., c),
        _ => (c, 0., x),
    };
    let m = lightness - c / 2.;
    let byte = |v: f32| (((v + m) * 255.).round().clamp(0., 255.)) as u32;
    byte(r) << 16 | byte(g) << 8 | byte(b)
}

/// Blends two RGB colors, `t` of the way from `a` to `b`.
pub fn mix_rgb(a: u32, b: u32, t: f32) -> u32 {
    let channel = |shift: u32| {
        let (a, b) = (((a >> shift) & 0xff) as f32, ((b >> shift) & 0xff) as f32);
        ((a + (b - a) * t).round() as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(rgb: u32) -> f32 {
        let linear = |channel: u32| {
            let s = (channel & 0xff) as f32 / 255.;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(rgb >> 16) + 0.7152 * linear(rgb >> 8) + 0.0722 * linear(rgb)
    }

    #[test]
    fn a_grey_space_glows_white_not_in_its_unpicked_hue() {
        let grey = SpaceTheme {
            colors: vec![color(0., 0.)],
            intensity: 0.,
            grain: false,
        };
        for dark in [true, false] {
            let glow = grey.glow_for_mode(dark);
            let (r, g, b) = (glow >> 16 & 0xff, glow >> 8 & 0xff, glow & 0xff);
            assert!(r == g && g == b, "{glow:06x} has a tint (dark={dark})");
        }
        assert!(
            relative_luminance(grey.glow_for_mode(true))
                > relative_luminance(grey.glow_for_mode(false))
        );
    }

    #[test]
    fn hsl_hits_the_primaries() {
        assert_eq!(hsl(0., 1., 0.5), 0xff0000);
        assert_eq!(hsl(120., 1., 0.5), 0x00ff00);
        assert_eq!(hsl(240., 1., 0.5), 0x0000ff);
        assert_eq!(hsl(-120., 1., 0.5), 0x0000ff);
        assert_eq!(hsl(42., 0., 1.), 0xffffff);
    }

    #[test]
    fn mix_rgb_blends_each_channel() {
        assert_eq!(mix_rgb(0x000000, 0xff8040, 0.5), 0x804020);
        assert_eq!(mix_rgb(0x123456, 0xabcdef, 0.), 0x123456);
    }
}
