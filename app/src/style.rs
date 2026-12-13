//! The glass look: palette, surfaces, and icons.
//!
//! There are two palettes, light and dark, and the window follows the
//! system's appearance between them. Each is built mostly from white or black
//! at some opacity, so the blurred desktop and the space's color behind the
//! window tint the whole UI.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    div, prelude::*, px, rgba, svg, BoxShadow, Div, Hsla, MouseDownEvent, SharedString, Window,
    WindowAppearance,
};

/// Every color the UI draws with, as RGBA.
pub struct Palette {
    pub glass: u32,
    pub glass_hover: u32,
    pub glass_active: u32,
    /// Glass laid over the page rather than the desktop. The page is not
    /// blurred, so this has to be mostly opaque to stay legible.
    pub glass_over_page: u32,
    /// A menu's own ground. Solid: a menu opens over tabs and icons, and
    /// what shows through one reads as clutter between its rows.
    pub menu: u32,
    pub stroke: u32,
    pub highlight: u32,
    pub shadow: u32,
    /// The soft shadow under a raised glass pane, and under a floating one.
    pub raised_shadow: u32,
    pub floating_shadow: u32,
    pub text: u32,
    pub text_dim: u32,
    pub text_faint: u32,
    pub accent: u32,
    /// Text on an accent-filled button.
    pub on_accent: u32,
    /// Selected text: a wash of the text's own color, so
    /// it sits in whatever space it is in, where a blue stood apart from all
    /// of them.
    pub selection: u32,
    pub danger: u32,
}

pub const DARK: Palette = Palette {
    glass: 0x262626ff,
    glass_hover: 0x303030ff,
    glass_active: 0x3a3a3aff,
    glass_over_page: 0x1f1f1ff5,
    menu: 0x262626ff,
    stroke: 0x383838ff,
    highlight: 0xffffff0d,
    shadow: 0x00000066,
    raised_shadow: 0x00000024,
    floating_shadow: 0x00000078,
    text: 0xe8eaedff,
    text_dim: 0x9aa0a6ff,
    text_faint: 0x8a9096ff,
    accent: 0x7b9cffff,
    on_accent: 0x171717ff,
    selection: 0x7b9cff38,
    danger: 0xff8f8fff,
};

/// Arc's light look: the active tab is a bright white pill on the tinted
/// glass, and text is near black.
pub const LIGHT: Palette = Palette {
    glass: 0xffffffff,
    glass_hover: 0xe8eaeef5,
    glass_active: 0xe5e7ebff,
    glass_over_page: 0xfffffff5,
    menu: 0xffffffff,
    stroke: 0xe2e5eaff,
    highlight: 0xffffff80,
    shadow: 0x00000024,
    raised_shadow: 0x00000012,
    floating_shadow: 0x00000030,
    text: 0x18191cff,
    text_dim: 0x5f6368ff,
    text_faint: 0x6b7280ff,
    accent: 0x2563ebff,
    on_accent: 0xffffffff,
    selection: 0x2563eb28,
    danger: 0xd43c3cff,
};

static DARK_MODE: AtomicBool = AtomicBool::new(true);

/// Follows the system's appearance. Returns whether it changed.
pub fn set_appearance(appearance: WindowAppearance) -> bool {
    // Dev tool: ORBIT_DEV_APPEARANCE=light or =dark overrides the system.
    let dark = match crate::dev::var("ORBIT_DEV_APPEARANCE").as_deref() {
        Ok("light") => false,
        Ok("dark") => true,
        _ => matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ),
    };
    DARK_MODE.swap(dark, Ordering::Relaxed) != dark
}

/// What a first run's window is painted in, where the welcome page is not:
/// `--page` in welcome.css, light and dark, so the two cannot be told apart.
const ONBOARDING_GROUND: (u32, u32) = (0xf4f4f2ff, 0x0d0d0dff);
/// The strip above the welcome page on a first run, which the window is
/// dragged by and the traffic lights sit in.
pub const ONBOARDING_STRIP: f32 = 38.;

/// The welcome page's own background, as the system looks now.
pub fn onboarding_ground() -> u32 {
    if is_dark() {
        ONBOARDING_GROUND.1
    } else {
        ONBOARDING_GROUND.0
    }
}

pub fn is_dark() -> bool {
    DARK_MODE.load(Ordering::Relaxed)
}

/// The palette for the system's current appearance.
pub fn colors() -> &'static Palette {
    if is_dark() {
        &DARK
    } else {
        &LIGHT
    }
}

pub fn rail_bg() -> u32 {
    if is_dark() {
        0x171717ff
    } else {
        0xf1f2f4ff
    }
}

pub fn canvas_bg() -> u32 {
    if is_dark() {
        0x1f1f1fff
    } else {
        0xffffffff
    }
}

fn tinted_rgb_for(dark: bool, tint: &str) -> Option<u32> {
    if tint == crate::settings::DEFAULT_BACKGROUND_TINT {
        return None;
    }
    let preset = crate::settings::find_background_tint(tint)?;
    let sat = preset.saturation * if dark { 0.85 } else { 0.72 };
    let light = if dark { 0.135 } else { 0.915 };
    Some(hsl(preset.hue, sat, light))
}

fn shell_rgb_for(dark: bool, tint: &str, strength: u8) -> u32 {
    let neutral = if dark { 0x171717 } else { 0xf1f2f4 };
    if strength == 0 {
        return neutral;
    }
    match tinted_rgb_for(dark, tint) {
        Some(tinted) => mix_rgb(neutral, tinted, (strength as f32 / 100.).clamp(0., 1.)),
        None => neutral,
    }
}

fn shell_alpha_for(dark: bool, material: crate::settings::BackgroundMaterial) -> u32 {
    match material {
        crate::settings::BackgroundMaterial::Solid => 0xff,
        crate::settings::BackgroundMaterial::Glass => {
            if dark {
                0xbe
            } else {
                0xc8
            }
        }
    }
}

pub fn shell_bg_for(
    dark: bool,
    material: crate::settings::BackgroundMaterial,
    tint: &str,
    strength: u8,
) -> u32 {
    let rgb = shell_rgb_for(dark, tint, strength);
    let alpha = shell_alpha_for(dark, material);
    (rgb << 8) | alpha
}

pub fn shell_bg() -> u32 {
    let s = crate::settings::current();
    shell_bg_for(
        is_dark(),
        s.background_material,
        &s.background_tint,
        s.background_tint_strength,
    )
}

pub fn floating_sidebar_bg_for(dark: bool, tint: &str, strength: u8) -> u32 {
    let rgb = shell_rgb_for(dark, tint, strength);
    let alpha = if dark { 0xf2 } else { 0xf6 };
    (rgb << 8) | alpha
}

pub fn floating_sidebar_bg() -> u32 {
    let s = crate::settings::current();
    floating_sidebar_bg_for(is_dark(), &s.background_tint, s.background_tint_strength)
}

pub fn island_surface_bg_for(
    dark: bool,
    material: crate::settings::BackgroundMaterial,
    tint: &str,
    strength: u8,
) -> u32 {
    let base = if dark { 0x1f1f1f } else { 0xffffff };
    let rgb = if strength > 0 {
        if let Some(tinted) = tinted_rgb_for(dark, tint) {
            let factor = match material {
                crate::settings::BackgroundMaterial::Solid => 0.08,
                crate::settings::BackgroundMaterial::Glass => 0.10,
            };
            mix_rgb(
                base,
                tinted,
                factor * (strength as f32 / 100.).clamp(0., 1.),
            )
        } else {
            base
        }
    } else {
        base
    };
    let alpha = match material {
        crate::settings::BackgroundMaterial::Solid => 0xff,
        crate::settings::BackgroundMaterial::Glass => {
            if dark {
                0xd8
            } else {
                0xe8
            }
        }
    };
    (rgb << 8) | alpha
}

pub fn island_surface_bg() -> u32 {
    let s = crate::settings::current();
    island_surface_bg_for(
        is_dark(),
        s.background_material,
        &s.background_tint,
        s.background_tint_strength,
    )
}

pub fn pill_active_bg() -> u32 {
    if is_dark() {
        0x2a2a2aff
    } else {
        0xe5e7ebff
    }
}

pub fn ring_active() -> u32 {
    if is_dark() {
        0x8a8f98ff
    } else {
        0x4b5563ff
    }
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

/// The soft light in a space's backdrop, in a window `width` by `height`:
/// its color and alpha, where its middle is, and how big it is.
fn backdrop_glow(theme: &SpaceTheme, width: f32, height: f32) -> (u32, u32, f32, f32, f32) {
    match theme.colors.len() {
        1 => (
            theme.shade(0, -0.6),
            0x66,
            width * 0.1,
            height * 0.05,
            width * 0.35,
        ),
        2 => (
            theme.shade(0, -0.3),
            0x4d,
            width * 0.05,
            height * 0.0,
            width * 0.3,
        ),
        _ => (
            theme.shade(2, 0.1),
            0xb3,
            width * 0.0,
            height * 0.95,
            width * 0.4,
        ),
    }
}

/// The window's background for a space.
pub fn space_backdrop(_theme: &SpaceTheme, size: gpui::Size<gpui::Pixels>) -> Div {
    let dark = is_dark();
    let s = crate::settings::current();
    let base_rgba = shell_bg();
    let has_tint =
        s.background_tint_strength > 0 && tinted_rgb_for(dark, &s.background_tint).is_some();
    let root = div().absolute().top_0().left_0().size_full();
    if !has_tint {
        return root.bg(rgba(base_rgba));
    }
    let rgb = base_rgba >> 8;
    let alpha = base_rgba & 0xff;
    let top_rgb = mix_rgb(rgb, 0xffffff, if dark { 0.03 } else { 0.08 });
    let bottom_rgb = mix_rgb(rgb, 0x000000, if dark { 0.10 } else { 0.04 });
    let gradient = root.bg(gpui::linear_gradient(
        150.,
        gpui::linear_color_stop(rgba((top_rgb << 8) | alpha), 0.),
        gpui::linear_color_stop(rgba((bottom_rgb << 8) | alpha), 1.),
    ));
    if s.background_material == crate::settings::BackgroundMaterial::Solid {
        gradient.child(grain(size, DITHER))
    } else {
        gradient
    }
}

/// How strong the grain is when it only breaks up the bands of a gradient.
const DITHER: f32 = 0.014;

/// Arc's grain: a fixed noise texture, tiled over the window, as strong as
/// `strength` (0 to 1).
fn grain(size: gpui::Size<gpui::Pixels>, strength: f32) -> Div {
    use std::sync::{Arc, OnceLock};
    static NOISE: OnceLock<Arc<gpui::RenderImage>> = OnceLock::new();
    // Drawn at half its pixel size, so each grain is one device pixel on a
    // Retina screen.
    const PIXELS: u32 = 384;
    const TILE: f32 = PIXELS as f32 / 2.;
    let noise = NOISE.get_or_init(|| {
        let mut state = 0x9e37_79b9_u32;
        let image = image::RgbaImage::from_fn(PIXELS, PIXELS, |_, _| {
            // xorshift32
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let value = (state >> 24) as u8;
            image::Rgba([value, value, value, 0xff])
        });
        Arc::new(gpui::RenderImage::new(vec![image::Frame::new(image)]))
    });
    let columns = (f32::from(size.width) / TILE).ceil() as usize;
    let rows = (f32::from(size.height) / TILE).ceil() as usize;
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .opacity(strength)
        .children((0..rows * columns).map(|tile| {
            gpui::img(gpui::ImageSource::Render(noise.clone()))
                .absolute()
                .left(px((tile % columns) as f32 * TILE))
                .top(px((tile / columns) as f32 * TILE))
                .size(px(TILE))
        }))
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

pub const SIDEBAR_WIDTH: f32 = 216.;
/// Where the traffic lights sit: the close button's top left corner.
pub const TRAFFIC_LIGHTS_ORIGIN: (f32, f32) = (14., 15.);
/// Height of the strip the traffic lights sit in.
pub const TITLEBAR_HEIGHT: f32 = 44.;
/// Room left of the titlebar controls for the traffic lights.
pub const TRAFFIC_LIGHTS_WIDTH: f32 = 76.;

pub fn icon(name: &str, color: impl Into<Hsla>) -> impl IntoElement {
    sized_icon(name, 16., color)
}

pub fn sized_icon(name: &str, size: f32, color: impl Into<Hsla>) -> impl IntoElement {
    svg()
        .path(SharedString::from(format!("icons/{name}.svg")))
        .size(px(size))
        .flex_shrink_0()
        .text_color(color)
}

/// The thin bright line along the top edge that makes a pane read as glass.
pub fn edge_highlight() -> BoxShadow {
    BoxShadow::new(px(0.), px(1.), rgba(colors().highlight).into()).inset()
}

/// The ring a control wears while it holds keyboard focus: a 2px accent
/// halo outside its edge, so it reads on any ground. Pair it with
/// `focus_visible`, which only shows it when focus came from the keyboard.
pub fn focus_ring() -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(0.), rgba(colors().accent).into()).spread_radius(px(2.))]
}

/// A raised glass surface: translucent fill, hairline border, lit top edge.
pub fn glass(element: Div) -> Div {
    element
        .bg(rgba(colors().glass))
        .border_1()
        .border_color(rgba(colors().stroke))
        .shadow(vec![
            edge_highlight(),
            BoxShadow::new(px(0.), px(2.), rgba(colors().raised_shadow).into()).blur_radius(px(6.)),
        ])
}

/// A floating glass panel over the page: command bar, find bar, toasts.
pub fn floating_glass() -> Div {
    div()
        .bg(rgba(colors().glass_over_page))
        .border_1()
        .border_color(rgba(colors().stroke))
        .shadow(vec![
            edge_highlight(),
            BoxShadow::new(px(0.), px(16.), rgba(colors().floating_shadow).into())
                .blur_radius(px(40.)),
        ])
}

/// A menu: what a right-click or a menu button opens. Its rows are
/// `menu_item`s, 4px inside it, so their corners follow its own.
pub fn menu_surface() -> Div {
    div()
        .bg(rgba(colors().menu))
        .border_1()
        .border_color(rgba(colors().stroke))
        .shadow(vec![
            edge_highlight(),
            BoxShadow::new(px(0.), px(12.), rgba(colors().floating_shadow).into())
                .blur_radius(px(32.)),
        ])
        .p_1()
        .rounded(px(12.))
        .flex()
        .flex_col()
        .text_color(rgba(colors().text))
}

/// The line that sets a menu's last, destructive row apart from the rest.
pub fn menu_separator() -> Div {
    div()
        .flex_shrink_0()
        .h(px(1.))
        .mx_2()
        .my_1()
        .bg(rgba(colors().stroke))
}

/// The background of a card that floats over the page as a piece of the
/// space: what the window's own backdrop is where the card lies, made solid
/// so nothing of the page shows through. `card` is the card's place in a
/// window of `size`, and `radius` its corners'. It fills the card.
///
/// It is put together again from flat layers, each rounded for itself,
/// because nothing here can clip the window's backdrop to round corners: the
/// gradient as it runs across the card, the glow as it falls on it, and the
/// grain.
pub fn space_card_backdrop(
    theme: &SpaceTheme,
    size: gpui::Size<gpui::Pixels>,
    card: gpui::Bounds<gpui::Pixels>,
    radius: f32,
) -> Div {
    card_backdrop(theme, size, card, radius, true)
}

fn card_backdrop(
    theme: &SpaceTheme,
    size: gpui::Size<gpui::Pixels>,
    card: gpui::Bounds<gpui::Pixels>,
    radius: f32,
    with_grain: bool,
) -> Div {
    let (width, height) = (f32::from(size.width), f32::from(size.height));
    let corner = |x: gpui::Pixels, y: gpui::Pixels| (f32::from(x), f32::from(y));
    let near = corner(card.origin.x, card.origin.y);
    let far = corner(
        card.origin.x + card.size.width,
        card.origin.y + card.size.height,
    );
    // How far along the window's gradient a point is: it runs at 150 degrees,
    // down and a little to the right.
    let (across, down) = (0.5_f32, 0.866_f32);
    let along = |(x, y): (f32, f32)| {
        let length = width * across + height * down;
        (((x - width / 2.) * across + (y - height / 2.) * down) / length + 0.5).clamp(0., 1.)
    };
    let (top, bottom) = theme.tint();
    let mix = |t: f32| mix_rgb(top, bottom, t);
    // How much of the glow reaches a point: all of it in the middle, none
    // twice its size away.
    let (glow, alpha, x, y, reach) = backdrop_glow(theme, width, height);
    let lit = |(px, py): (f32, f32)| {
        let away = ((px - x).powi(2) + (py - y).powi(2)).sqrt();
        let share = (1. - away / (2. * reach)).clamp(0., 1.);
        glow << 8 | (alpha as f32 * share) as u32
    };
    let strength = if theme.grain {
        if is_dark() {
            0.045
        } else {
            0.06
        }
    } else {
        DITHER
    };
    let layer = || {
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .rounded(px(radius))
    };
    let color = layer()
        .overflow_hidden()
        .bg(gpui::linear_gradient(
            150.,
            gpui::linear_color_stop(gpui::rgb(mix(along(near))), 0.),
            gpui::linear_color_stop(gpui::rgb(mix(along(far))), 1.),
        ))
        .child(layer().bg(gpui::linear_gradient(
            150.,
            gpui::linear_color_stop(rgba(lit(near)), 0.),
            gpui::linear_color_stop(rgba(lit(far)), 1.),
        )));
    if with_grain {
        color.child(grain(card.size, strength))
    } else {
        color
    }
}

/// The same with no grain at all, not even what keeps a gradient from
/// banding: for a small card with small things on it, where any grain is
/// noise behind them.
pub fn space_card_color(
    theme: &SpaceTheme,
    size: gpui::Size<gpui::Pixels>,
    card: gpui::Bounds<gpui::Pixels>,
    radius: f32,
) -> Div {
    card_backdrop(theme, size, card, radius, false)
}

/// The shadow under the page. On a light backdrop it is wide and soft. On
/// a dark one it is kept close: a wide shadow there fades through only a
/// few shades of near-black, each a stripe several points across with a
/// sharp edge, and they show as lines down the sidebar, curling round the
/// page's corner.
pub fn page_card_shadow() -> Vec<BoxShadow> {
    let (down, blur) = if is_dark() { (3., 10.) } else { (12., 32.) };
    vec![
        BoxShadow::new(px(0.), px(down), rgba(colors().shadow).into()).blur_radius(px(blur)),
        BoxShadow::new(px(0.), px(1.), rgba(0x0000003d).into()).blur_radius(px(3.)),
    ]
}

pub fn main_island_border_for(dark: bool, material: crate::settings::BackgroundMaterial) -> u32 {
    if dark {
        match material {
            crate::settings::BackgroundMaterial::Glass => 0xffffff18,
            crate::settings::BackgroundMaterial::Solid => 0xffffff12,
        }
    } else {
        0x00000014
    }
}

/// Subtle rim border for the inset main browser island.
pub fn main_island_border() -> u32 {
    main_island_border_for(is_dark(), crate::settings::current().background_material)
}

/// Soft ambient elevation + top specular edge highlight for the inset main
/// browser island.
pub fn main_island_shadow() -> Vec<BoxShadow> {
    if is_dark() {
        vec![
            edge_highlight(),
            BoxShadow::new(px(0.), px(4.), rgba(0x00000052).into()).blur_radius(px(14.)),
            BoxShadow::new(px(0.), px(1.), rgba(0x00000038).into()).blur_radius(px(3.)),
        ]
    } else {
        vec![
            edge_highlight(),
            BoxShadow::new(px(0.), px(6.), rgba(0x0f172a14).into()).blur_radius(px(20.)),
            BoxShadow::new(px(0.), px(1.), rgba(0x0f172a0a).into()).blur_radius(px(4.)),
        ]
    }
}

/// The shadow under a card that floats over the page in the space's own
/// color: the hover sidebar, and what is made to match it.
pub fn floating_card_shadow() -> Vec<BoxShadow> {
    vec![
        edge_highlight(),
        BoxShadow::new(px(0.), px(12.), rgba(colors().shadow).into()).blur_radius(px(32.)),
    ]
}

/// Lets a strip of the window drag it around, the way a native titlebar does.
pub fn window_drag_handle(event: &MouseDownEvent, window: &mut Window, _: &mut gpui::App) {
    if event.click_count == 2 {
        window.titlebar_double_click();
    } else {
        window.start_window_move();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(rgb: u32) -> f32 {
        let linear = |channel: u32| {
            let c = (channel & 0xff) as f32 / 255.;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(rgb >> 16) + 0.7152 * linear(rgb >> 8) + 0.0722 * linear(rgb)
    }

    fn contrast_ratio(a_rgb: u32, b_rgb: u32) -> f32 {
        let l1 = relative_luminance(a_rgb);
        let l2 = relative_luminance(b_rgb);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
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
    fn light_mode_graphite_glow_has_clear_contrast() {
        let graphite = theme_preset(0);
        let light_glow = graphite.glow_for_mode(false);
        let dark_glow = graphite.glow_for_mode(true);
        let light_glass_rgb = LIGHT.glass >> 8;
        let dark_glass_rgb = DARK.glass >> 8;
        let light_surface_rgb = hsl(
            graphite.colors[0].hue,
            graphite.colors[0].saturation * (0.4 + 0.6 * graphite.intensity),
            0.94 - 0.15 * graphite.intensity,
        );

        let on_glass = contrast_ratio(light_glow, light_glass_rgb);
        let on_surface = contrast_ratio(light_glow, light_surface_rgb);
        let on_dark = contrast_ratio(dark_glow, dark_glass_rgb);
        assert!(
            on_glass >= 4.5,
            "light Graphite glow {light_glow:06x} contrast on white glass is only {on_glass:.2}:1"
        );
        assert!(
            on_surface >= 4.5,
            "light Graphite glow {light_glow:06x} contrast on card surface is only {on_surface:.2}:1"
        );
        assert!(
            on_dark >= 4.5,
            "dark Graphite glow {dark_glow:06x} contrast on dark glass is only {on_dark:.2}:1"
        );

        let indigo = theme_preset(1);
        assert!(
            relative_luminance(indigo.glow_for_mode(false))
                < relative_luminance(indigo.glow_for_mode(true))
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

    #[test]
    fn dark_hover_and_active_lift_above_glass() {
        let luminance = |rgba: u32| -> u32 {
            let r = (rgba >> 24) & 0xff;
            let g = (rgba >> 16) & 0xff;
            let b = (rgba >> 8) & 0xff;
            r + g + b
        };
        assert!(luminance(DARK.glass_hover) > luminance(DARK.glass));
        assert!(luminance(DARK.glass_active) > luminance(DARK.glass_hover));
        assert_ne!(LIGHT.glass_hover, LIGHT.glass);
        assert_ne!(LIGHT.glass_active, LIGHT.glass_hover);
    }

    #[test]
    fn solid_graphite_matches_neutral_rail_and_canvas() {
        use crate::settings::BackgroundMaterial;
        assert_eq!(
            shell_bg_for(true, BackgroundMaterial::Solid, "graphite", 45),
            0x171717ff
        );
        assert_eq!(
            shell_bg_for(false, BackgroundMaterial::Solid, "graphite", 45),
            0xf1f2f4ff
        );
        assert_eq!(
            island_surface_bg_for(true, BackgroundMaterial::Solid, "graphite", 45),
            0x1f1f1fff
        );
        assert_eq!(
            island_surface_bg_for(false, BackgroundMaterial::Solid, "graphite", 45),
            0xffffffff
        );
    }

    #[test]
    fn glass_material_uses_translucent_alpha_and_floating_sidebar_stays_opaque_enough() {
        use crate::settings::BackgroundMaterial;
        for dark in [true, false] {
            let shell = shell_bg_for(dark, BackgroundMaterial::Glass, "indigo", 45);
            let island = island_surface_bg_for(dark, BackgroundMaterial::Glass, "indigo", 45);
            let floating = floating_sidebar_bg_for(dark, "indigo", 45);
            assert!((shell & 0xff) < 0xff);
            assert!((island & 0xff) < 0xff);
            assert!((floating & 0xff) >= 0xf0);
        }
        assert_eq!(
            main_island_border_for(true, BackgroundMaterial::Glass),
            0xffffff18
        );
        assert_eq!(
            main_island_border_for(true, BackgroundMaterial::Solid),
            0xffffff12
        );
        assert_eq!(
            main_island_border_for(false, BackgroundMaterial::Glass),
            0x00000014
        );
    }

    #[test]
    fn non_graphite_tints_shift_rgb_smoothly_with_strength() {
        use crate::settings::BackgroundMaterial;
        let zero = shell_bg_for(true, BackgroundMaterial::Solid, "indigo", 0) >> 8;
        let mid = shell_bg_for(true, BackgroundMaterial::Solid, "indigo", 45) >> 8;
        let full = shell_bg_for(true, BackgroundMaterial::Solid, "indigo", 100) >> 8;
        assert_eq!(zero, 0x171717);
        assert_ne!(mid, zero);
        assert_ne!(full, mid);
        let blue = |rgb: u32| (rgb & 0xff) as i32;
        let red = |rgb: u32| ((rgb >> 16) & 0xff) as i32;
        assert!(blue(mid) > red(mid));
        assert!(blue(full) >= blue(mid));
    }
}
