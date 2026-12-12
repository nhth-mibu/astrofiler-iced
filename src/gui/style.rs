//! Colourful, Slint-like look for the Iced GUI: named themes with a two-colour
//! accent, rounded gradient buttons, tonal secondary buttons and soft cards.
//!
//! Self-contained (depends only on `iced`), so it can be copied into other
//! Iced 0.14 projects: pick a [`Look`], call [`Look::theme`] from the
//! application's `.theme(..)`, and pass the functions below to `.style(..)`.

use iced::border::Radius;
use iced::gradient::Linear;
use iced::widget::{button, container, text_input};
use iced::{Background, Border, Color, Gradient, Radians, Shadow, Theme, Vector};

/// One selectable theme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    /// Saved in the config file.
    pub id: &'static str,
    /// Shown in settings.
    pub label: &'static str,
    pub dark: bool,
    background: Color,
    text: Color,
    /// Start and end of the accent gradient.
    accent: Color,
    accent2: Color,
}

const fn hex(rgb: u32) -> Color {
    Color::from_rgb8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

const fn look(
    id: &'static str,
    label: &'static str,
    dark: bool,
    bg: u32,
    fg: u32,
    a: u32,
    b: u32,
) -> Look {
    Look {
        id,
        label,
        dark,
        background: hex(bg),
        text: hex(fg),
        accent: hex(a),
        accent2: hex(b),
    }
}

/// Every theme, in the order settings shows them. "dark" and "light" keep the
/// ids older configs used.
pub const LOOKS: &[Look] = &[
    look(
        "dark", "Midnight", true, 0x17161f, 0xecebf5, 0x7c5cff, 0x4f8bff,
    ),
    look(
        "nebula", "Nebula", true, 0x1a1024, 0xf3e9fb, 0xd946ef, 0x8b5cf6,
    ),
    look(
        "aurora", "Aurora", true, 0x0e1b1d, 0xe4f5f2, 0x14b8a6, 0x22c55e,
    ),
    look(
        "sunset", "Sunset", true, 0x1f1514, 0xfbece6, 0xff7a45, 0xf43f5e,
    ),
    look(
        "light", "Daylight", false, 0xf6f6fb, 0x1d1b26, 0x4f6bff, 0x8b5cf6,
    ),
    look(
        "ocean", "Ocean", false, 0xeef6fb, 0x0f2433, 0x0284c7, 0x06b6d4,
    ),
    look(
        "blossom", "Blossom", false, 0xfdf2f8, 0x2a1324, 0xdb2777, 0xf97316,
    ),
];

impl Look {
    /// The theme saved under `id`; unknown ids get the first one.
    pub fn find(id: &str) -> Look {
        LOOKS
            .iter()
            .copied()
            .find(|l| l.id.eq_ignore_ascii_case(id))
            .unwrap_or(LOOKS[0])
    }

    /// The Iced theme for this look. The accent pair is recovered from the
    /// palette by the style functions, via [`accents`].
    pub fn theme(self) -> Theme {
        Theme::custom(
            self.label,
            iced::theme::Palette {
                background: self.background,
                text: self.text,
                primary: self.accent,
                success: hex(0x22c55e),
                warning: hex(0xf59e0b),
                danger: hex(0xef4444),
            },
        )
    }

    /// The accent colour, for a swatch.
    pub fn swatch(self) -> (Color, Color) {
        (self.accent, self.accent2)
    }
}

/// The look a theme was made from, matched by name.
fn look_of(theme: &Theme) -> Look {
    let name = theme.to_string();
    LOOKS
        .iter()
        .copied()
        .find(|l| l.label == name)
        .unwrap_or_else(|| {
            Look::find(if theme.extended_palette().is_dark {
                "dark"
            } else {
                "light"
            })
        })
}

fn accents(theme: &Theme) -> (Color, Color) {
    look_of(theme).swatch()
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

fn lighten(c: Color, t: f32) -> Color {
    mix(c, Color::WHITE, t)
}

fn darken(c: Color, t: f32) -> Color {
    mix(c, Color::BLACK, t)
}

fn gradient(a: Color, b: Color) -> Background {
    Background::Gradient(Gradient::Linear(
        Linear::new(Radians(std::f32::consts::FRAC_PI_2))
            .add_stop(0.0, a)
            .add_stop(1.0, b),
    ))
}

const RADIUS: f32 = 8.0;
const PILL: f32 = 999.0;

fn shadow(c: Color, blur: f32) -> Shadow {
    Shadow {
        color: c.scale_alpha(0.35),
        offset: Vector::new(0.0, 2.0),
        blur_radius: blur,
    }
}

fn gradient_button(theme: &Theme, status: button::Status, radius: f32) -> button::Style {
    let (a, b) = accents(theme);
    let (a, b, lift) = match status {
        button::Status::Hovered => (lighten(a, 0.12), lighten(b, 0.12), 8.0),
        button::Status::Pressed => (darken(a, 0.12), darken(b, 0.12), 0.0),
        _ => (a, b, 4.0),
    };
    let style = button::Style {
        background: Some(gradient(a, b)),
        text_color: Color::WHITE,
        border: Border {
            radius: Radius::from(radius),
            ..Border::default()
        },
        shadow: if lift > 0.0 {
            shadow(a, lift)
        } else {
            Shadow::default()
        },
        snap: true,
    };
    if status == button::Status::Disabled {
        disabled(theme, style)
    } else {
        style
    }
}

fn disabled(theme: &Theme, style: button::Style) -> button::Style {
    let p = theme.extended_palette();
    button::Style {
        background: Some(Background::Color(
            p.background.strong.color.scale_alpha(0.5),
        )),
        text_color: p.background.base.text.scale_alpha(0.4),
        shadow: Shadow::default(),
        ..style
    }
}

/// The main action: accent gradient, white text, soft glow.
pub fn primary(theme: &Theme, status: button::Status) -> button::Style {
    gradient_button(theme, status, RADIUS)
}

fn tinted(theme: &Theme, status: button::Status, tint: Color, rest: f32) -> button::Style {
    let p = theme.extended_palette();
    let alpha = match status {
        button::Status::Hovered => rest + 0.12,
        button::Status::Pressed => rest + 0.22,
        _ => rest,
    };
    let text = if p.is_dark {
        lighten(tint, 0.35)
    } else {
        darken(tint, 0.2)
    };
    let style = button::Style {
        background: Some(Background::Color(tint.scale_alpha(alpha))),
        text_color: text,
        border: Border {
            color: tint.scale_alpha(0.35),
            width: if rest > 0.0 { 1.0 } else { 0.0 },
            radius: Radius::from(RADIUS),
        },
        shadow: Shadow::default(),
        snap: true,
    };
    if status == button::Status::Disabled {
        disabled(
            theme,
            button::Style {
                border: Border::default(),
                ..style
            },
        )
    } else {
        style
    }
}

/// A complementary action: a soft wash of the accent with accent text.
pub fn tonal(theme: &Theme, status: button::Status) -> button::Style {
    tinted(theme, status, accents(theme).0, 0.14)
}

/// A destructive action: like [`tonal`], in red.
pub fn danger(theme: &Theme, status: button::Status) -> button::Style {
    tinted(theme, status, theme.palette().danger, 0.14)
}

/// No background until hovered.
pub fn ghost(theme: &Theme, status: button::Status) -> button::Style {
    let mut s = tinted(theme, status, accents(theme).0, 0.0);
    if status == button::Status::Active {
        s.text_color = theme.palette().text;
    }
    s
}

/// A navigation tab: a gradient pill when chosen, a ghost pill otherwise.
pub fn tab(on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        if on {
            gradient_button(theme, status, PILL)
        } else {
            let mut s = ghost(theme, status);
            s.border.radius = Radius::from(PILL);
            s
        }
    }
}

/// A round colour swatch that picks a theme; ringed when chosen.
pub fn swatch(look: Look, on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let (a, b) = look.swatch();
        let ring = if on {
            theme.palette().text
        } else if status == button::Status::Hovered {
            theme.palette().text.scale_alpha(0.5)
        } else {
            Color::TRANSPARENT
        };
        button::Style {
            background: Some(gradient(a, b)),
            text_color: Color::WHITE,
            border: Border {
                color: ring,
                width: 2.0,
                radius: Radius::from(PILL),
            },
            shadow: shadow(a, if on { 8.0 } else { 3.0 }),
            snap: true,
        }
    }
}

/// A raised panel.
pub fn card(theme: &Theme) -> container::Style {
    let p = theme.extended_palette();
    let (a, _) = accents(theme);
    container::Style {
        background: Some(Background::Color(mix(p.background.base.color, a, 0.05))),
        border: Border {
            color: a.scale_alpha(0.25),
            width: 1.0,
            radius: Radius::from(12.0),
        },
        shadow: Shadow {
            color: Color::BLACK.scale_alpha(if p.is_dark { 0.4 } else { 0.12 }),
            offset: Vector::new(0.0, 4.0),
            blur_radius: 16.0,
        },
        ..container::Style::default()
    }
}

/// The top bar: a faint wash of both accents.
pub fn header(theme: &Theme) -> container::Style {
    let p = theme.extended_palette();
    let (a, b) = accents(theme);
    let bg = p.background.base.color;
    container::Style {
        background: Some(gradient(mix(bg, a, 0.14), mix(bg, b, 0.10))),
        border: Border {
            color: a.scale_alpha(0.3),
            width: 1.0,
            radius: Radius::from(12.0),
        },
        ..container::Style::default()
    }
}

/// Rounded text field with an accent focus ring.
pub fn input(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let mut s = text_input::default(theme, status);
    s.border.radius = Radius::from(RADIUS);
    if let text_input::Status::Focused { .. } = status {
        s.border.color = accents(theme).0;
        s.border.width = 2.0;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_old_ids_still_work() {
        let mut ids: Vec<_> = LOOKS.iter().map(|l| l.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), LOOKS.len());
        assert_eq!(Look::find("light").label, "Daylight");
        assert_eq!(Look::find("DARK").label, "Midnight");
        assert_eq!(Look::find("nonsense").id, "dark");
    }

    #[test]
    fn theme_maps_back_to_its_look() {
        for l in LOOKS {
            assert_eq!(look_of(&l.theme()), *l);
            assert_eq!(l.theme().extended_palette().is_dark, l.dark, "{}", l.id);
        }
    }
}
