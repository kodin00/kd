//! Colours. Everything is drawn in truecolor, then the finished frame is brought down to what the
//! terminal can show, so no widget has to think about colour depth.

use ratatui::{
    buffer::Buffer,
    style::{Color, Modifier, Style},
};

use crate::config::{Mode, ProviderId};

pub const BLACK: Color = Color::Rgb(0, 0, 0);
pub const FG: Color = Color::Rgb(237, 237, 237);
/// Secondary text.
pub const MUTED: Color = Color::Rgb(154, 154, 154);
/// Rules and gutters.
pub const RULE: Color = Color::Rgb(64, 64, 64);
/// Borders, chips and the selection.
pub const PURPLE: Color = Color::Rgb(91, 33, 182);
/// The same accent where it is text, light enough to read on black.
pub const LILAC: Color = Color::Rgb(139, 92, 246);
/// Done.
pub const OK: Color = Color::Rgb(34, 197, 94);
/// Needs attention.
pub const WARN: Color = Color::Rgb(245, 158, 11);
/// Failed.
pub const ERR: Color = Color::Rgb(239, 68, 68);

/// One truecolor value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// Blends towards `other`. `t` is clamped to `0..=1`.
    #[must_use]
    pub fn mix(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let lerp = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
        Self(
            lerp(self.0, other.0),
            lerp(self.1, other.1),
            lerp(self.2, other.2),
        )
    }

    /// Perceived brightness, `0..=255`.
    #[must_use]
    pub fn luma(self) -> f32 {
        0.299 * f32::from(self.0) + 0.587 * f32::from(self.1) + 0.114 * f32::from(self.2)
    }

    /// The closest entry in the fixed part of the 256 colour palette.
    #[must_use]
    pub fn ansi256(self) -> u8 {
        const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
        let nearest = |v: u8| {
            (0..6usize)
                .min_by_key(|i| STEPS[*i].abs_diff(v))
                .unwrap_or_default()
        };
        let distance = |c: Self| {
            let d = |a: u8, b: u8| i32::from(a.abs_diff(b)).pow(2);
            d(self.0, c.0) + d(self.1, c.1) + d(self.2, c.2)
        };
        let (r, g, b) = (nearest(self.0), nearest(self.1), nearest(self.2));
        let cube = Self(STEPS[r], STEPS[g], STEPS[b]);
        let step = (((self.luma() - 8.0) / 10.0).round().clamp(0.0, 23.0)) as u8;
        let grey = 8 + step * 10;
        // Greys are often the closer match for dim colours, but they drain the gradients.
        let chroma = self.0.max(self.1).max(self.2) - self.0.min(self.1).min(self.2);
        if chroma < 40 && distance(Self(grey, grey, grey)) < distance(cube) {
            232 + step
        } else {
            (16 + 36 * r + 6 * g + b) as u8
        }
    }
}

impl From<Rgb> for Color {
    fn from(Rgb(r, g, b): Rgb) -> Self {
        Self::Rgb(r, g, b)
    }
}

/// What the terminal can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Depth {
    #[default]
    True,
    Ansi256,
    /// `NO_COLOR`: only bold, dim and reverse video.
    Mono,
}

impl Depth {
    /// Reads `NO_COLOR` and `COLORTERM` through an environment lookup.
    #[must_use]
    pub fn detect(var: impl Fn(&str) -> Option<String>) -> Self {
        if var("NO_COLOR").is_some_and(|v| !v.is_empty()) {
            return Self::Mono;
        }
        match var("COLORTERM").as_deref() {
            Some("truecolor" | "24bit") => Self::True,
            _ => Self::Ansi256,
        }
    }

    /// Rewrites a finished frame for this depth.
    pub fn apply(self, buf: &mut Buffer, theme: &Theme) {
        if self == Self::True {
            return;
        }
        for cell in &mut buf.content {
            if self == Self::Ansi256 {
                cell.fg = index(cell.fg);
                cell.bg = index(cell.bg);
                continue;
            }
            // Without colour, a bright background becomes reverse video and a faint foreground
            // becomes dim, which keeps chips and hierarchy readable.
            if luma(cell.bg).is_some_and(|l| l > 80.0) {
                cell.modifier |= Modifier::REVERSED;
            } else if luma(cell.fg).is_some_and(|l| l < theme.muted.luma() + 8.0) {
                cell.modifier |= Modifier::DIM;
            }
            cell.fg = Color::Reset;
            cell.bg = Color::Reset;
        }
    }
}

fn luma(color: Color) -> Option<f32> {
    match color {
        Color::Rgb(r, g, b) => Some(Rgb(r, g, b).luma()),
        _ => None,
    }
}

fn index(color: Color) -> Color {
    match color {
        Color::Rgb(r, g, b) => Color::Indexed(Rgb(r, g, b).ansi256()),
        other => other,
    }
}

/// A named palette.
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub name: &'static str,
    pub about: &'static str,
    /// The night behind everything.
    pub bg: Rgb,
    /// The crew board and code blocks.
    pub panel: Rgb,
    /// User prompts, popups, the selected row.
    pub raised: Rgb,
    /// Resting borders and rules.
    pub line: Rgb,
    pub fg: Rgb,
    pub muted: Rgb,
    pub faint: Rgb,
    /// The signature sweep, left to right.
    pub sweep: [Rgb; 3],
    pub ok: Rgb,
    pub warn: Rgb,
    pub err: Rgb,
    /// How far provider colours drift towards the text colour, for quieter themes.
    pub hush: f32,
}

/// Every theme, default first.
pub const THEMES: [Theme; 3] = [
    Theme {
        name: "neon-jakarta",
        about: "wet asphalt and neon signs after midnight",
        bg: Rgb(10, 7, 20),
        panel: Rgb(17, 12, 32),
        raised: Rgb(33, 22, 56),
        line: Rgb(66, 50, 100),
        fg: Rgb(236, 230, 248),
        muted: Rgb(155, 143, 186),
        faint: Rgb(122, 108, 160),
        sweep: [Rgb(255, 45, 149), Rgb(255, 146, 60), Rgb(33, 222, 200)],
        ok: Rgb(61, 226, 160),
        warn: Rgb(255, 196, 84),
        err: Rgb(255, 82, 104),
        hush: 0.0,
    },
    Theme {
        name: "batik",
        about: "sogan browns, cream wax and indigo dye",
        bg: Rgb(27, 17, 11),
        panel: Rgb(38, 25, 16),
        raised: Rgb(60, 40, 25),
        line: Rgb(104, 74, 46),
        fg: Rgb(246, 232, 205),
        muted: Rgb(190, 163, 125),
        faint: Rgb(156, 127, 92),
        sweep: [Rgb(232, 149, 66), Rgb(247, 222, 172), Rgb(112, 134, 226)],
        ok: Rgb(163, 196, 104),
        warn: Rgb(245, 190, 80),
        err: Rgb(232, 96, 72),
        hush: 0.18,
    },
    Theme {
        name: "kopi",
        about: "black coffee, no sugar",
        bg: Rgb(17, 16, 15),
        panel: Rgb(24, 23, 21),
        raised: Rgb(42, 39, 36),
        line: Rgb(70, 65, 60),
        fg: Rgb(226, 220, 211),
        muted: Rgb(155, 147, 137),
        faint: Rgb(126, 118, 110),
        sweep: [Rgb(128, 116, 104), Rgb(206, 176, 138), Rgb(238, 229, 214)],
        ok: Rgb(168, 184, 146),
        warn: Rgb(219, 181, 118),
        err: Rgb(214, 118, 100),
        hush: 0.6,
    },
];

impl Theme {
    /// Looks a theme up by name.
    #[must_use]
    pub fn find(name: &str) -> Option<Self> {
        THEMES.into_iter().find(|theme| theme.name == name)
    }

    /// Like [`Theme::find`], falling back to the default.
    #[must_use]
    pub fn named(name: &str) -> Self {
        let [default, ..] = THEMES;
        Self::find(name).unwrap_or(default)
    }

    /// The signature gradient at `t` in `0..=1`.
    #[must_use]
    pub fn sweep(&self, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0) * 2.0;
        let [a, b, c] = self.sweep;
        if t < 1.0 {
            a.mix(b, t)
        } else {
            b.mix(c, t - 1.0)
        }
    }

    /// The gradient run there and back, so it can scroll without a seam.
    #[must_use]
    pub fn wave(&self, t: f32) -> Rgb {
        let t = t.rem_euclid(1.0) * 2.0;
        self.sweep(if t > 1.0 { 2.0 - t } else { t })
    }

    /// A provider's own colour.
    #[must_use]
    pub fn provider(&self, id: ProviderId) -> Rgb {
        let brand = match id {
            ProviderId::Claude => Rgb(240, 128, 92),
            ProviderId::Antigravity => Rgb(86, 156, 255),
            ProviderId::Kiro => Rgb(178, 120, 255),
            ProviderId::Codex => Rgb(40, 212, 168),
        };
        brand.mix(self.fg, self.hush)
    }

    #[must_use]
    pub fn mode(&self, mode: Mode) -> Rgb {
        match mode {
            Mode::Plan => self.sweep[2],
            Mode::Ask => self.ok,
            Mode::Edits => self.warn,
            Mode::Yolo => self.err,
        }
    }

    /// Plain text on the base background.
    #[must_use]
    pub fn base(&self) -> Style {
        Style::new().fg(self.fg.into()).bg(self.bg.into())
    }
}

/// The glyph on a provider's badge.
#[must_use]
pub const fn glyph(id: ProviderId) -> &'static str {
    match id {
        ProviderId::Claude => "✺",
        ProviderId::Antigravity => "▲",
        ProviderId::Kiro => "◈",
        ProviderId::Codex => "◉",
    }
}

/// Foreground-only style, the most common thing to want.
#[must_use]
pub fn ink(color: impl Into<Color>) -> Style {
    Style::new().fg(color.into())
}

/// Bold text in a colour.
#[must_use]
pub const fn bold(color: Color) -> Style {
    Style::new().fg(color).add_modifier(Modifier::BOLD)
}

/// White on purple: chips and whatever is selected.
#[must_use]
pub const fn selected() -> Style {
    bold(FG).bg(PURPLE)
}

/// A solid chip: dark text on a colour.
#[must_use]
pub fn chip(theme: &Theme, color: Rgb) -> Style {
    Style::new()
        .fg(theme.bg.into())
        .bg(color.into())
        .add_modifier(Modifier::BOLD)
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;

    use super::*;

    #[test]
    fn unknown_theme_falls_back_to_neon() {
        assert_eq!(Theme::named("nope").name, "neon-jakarta");
        assert_eq!(Theme::named("kopi").name, "kopi");
        assert!(Theme::find("nope").is_none());
    }

    #[test]
    fn text_is_readable_on_every_surface() {
        let linear = |v: u8| (f32::from(v) / 255.0).powf(2.2);
        let light = |c: Rgb| 0.2126 * linear(c.0) + 0.7152 * linear(c.1) + 0.0722 * linear(c.2);
        let contrast = |a: Rgb, b: Rgb| (light(a) + 0.05) / (light(b) + 0.05);
        for theme in THEMES {
            for surface in [theme.bg, theme.panel, theme.raised] {
                assert!(contrast(theme.fg, surface) > 7.0, "{}", theme.name);
                assert!(contrast(theme.muted, surface) > 4.0, "{}", theme.name);
                for color in [theme.ok, theme.warn, theme.err] {
                    assert!(contrast(color, surface) > 4.0, "{}", theme.name);
                }
                for id in ProviderId::ALL {
                    assert!(contrast(theme.provider(id), surface) > 4.0);
                }
            }
        }
    }

    #[test]
    fn gradients_hit_their_stops_and_loop() {
        let theme = Theme::named("neon-jakarta");
        assert_eq!(theme.sweep(0.0), theme.sweep[0]);
        assert_eq!(theme.sweep(0.5), theme.sweep[1]);
        assert_eq!(theme.sweep(9.0), theme.sweep[2]);
        assert_eq!(theme.wave(0.0), theme.wave(1.0));
        assert_eq!(theme.wave(0.25), theme.wave(-0.25));
    }

    #[test]
    fn depth_comes_from_the_environment() {
        let env = |pairs: &'static [(&str, &str)]| {
            Depth::detect(|key| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| (*v).to_string())
            })
        };
        assert_eq!(env(&[("COLORTERM", "truecolor")]), Depth::True);
        assert_eq!(env(&[("COLORTERM", "24bit")]), Depth::True);
        assert_eq!(env(&[]), Depth::Ansi256);
        assert_eq!(
            env(&[("COLORTERM", "truecolor"), ("NO_COLOR", "1")]),
            Depth::Mono
        );
        assert_eq!(
            env(&[("COLORTERM", "24bit"), ("NO_COLOR", "")]),
            Depth::True
        );
    }

    #[test]
    fn quantising_picks_close_colours() {
        assert_eq!(Rgb(0, 0, 0).ansi256(), 16);
        assert_eq!(Rgb(255, 255, 255).ansi256(), 231);
        assert_eq!(Rgb(255, 0, 0).ansi256(), 196);
        assert_eq!(Rgb(128, 128, 128).ansi256(), 244);
        assert_eq!(Rgb(120, 70, 60).ansi256(), 95);
    }

    #[test]
    fn frames_are_rewritten_for_the_terminal() {
        let theme = Theme::named("");
        let mut frame = Buffer::empty(Rect::new(0, 0, 3, 1));
        frame.set_string(0, 0, "a", ink(theme.faint));
        frame.set_string(1, 0, "b", chip(&theme, theme.warn));
        let mut same = frame.clone();
        Depth::True.apply(&mut same, &theme);
        assert_eq!(same, frame);
        let mut indexed = frame.clone();
        Depth::Ansi256.apply(&mut indexed, &theme);
        assert!(matches!(indexed[(0, 0)].fg, Color::Indexed(_)));
        assert_eq!(indexed[(2, 0)].fg, Color::Reset);
        Depth::Mono.apply(&mut frame, &theme);
        assert!(
            frame
                .content
                .iter()
                .all(|c| (c.fg, c.bg) == (Color::Reset, Color::Reset))
        );
        assert!(frame[(0, 0)].modifier.contains(Modifier::DIM));
        assert!(frame[(1, 0)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn modes_and_badges_are_distinct() {
        let theme = Theme::named("");
        let modes: Vec<_> = Mode::ALL.map(|m| theme.mode(m)).to_vec();
        let glyphs: Vec<_> = ProviderId::ALL.map(glyph).to_vec();
        for i in 0..4 {
            assert!(!modes[i + 1..].contains(&modes[i]));
            assert!(!glyphs[i + 1..].contains(&glyphs[i]));
        }
    }
}
