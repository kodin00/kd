//! The one look: white on black with purple. Everything is drawn in truecolor, then the finished
//! frame is brought down to what the terminal can show.

use ratatui::{
    buffer::Buffer,
    style::{Color, Modifier, Style},
};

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

/// The palette's closest entries in the fixed part of the 256 colours.
const INDEXED: [(Color, u8); 9] = [
    (BLACK, 16),
    (FG, 255),
    (MUTED, 247),
    (RULE, 238),
    (PURPLE, 55),
    (LILAC, 99),
    (OK, 41),
    (WARN, 214),
    (ERR, 203),
];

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
    pub fn apply(self, buf: &mut Buffer) {
        if self == Self::True {
            return;
        }
        for cell in &mut buf.content {
            if self == Self::Ansi256 {
                cell.fg = index(cell.fg);
                cell.bg = index(cell.bg);
                continue;
            }
            // Without colour, chips turn into reverse video and quiet text into dim text.
            if !matches!(cell.bg, BLACK | Color::Reset) {
                cell.modifier |= Modifier::REVERSED;
            } else if matches!(cell.fg, MUTED | RULE) {
                cell.modifier |= Modifier::DIM;
            }
            cell.fg = Color::Reset;
            cell.bg = Color::Reset;
        }
    }
}

fn index(color: Color) -> Color {
    INDEXED
        .iter()
        .find(|(from, _)| *from == color)
        .map_or(color, |(_, to)| Color::Indexed(*to))
}

/// Foreground-only style, the most common thing to want.
#[must_use]
pub const fn ink(color: Color) -> Style {
    Style::new().fg(color)
}

/// Bold text in a colour.
#[must_use]
pub const fn bold(color: Color) -> Style {
    ink(color).add_modifier(Modifier::BOLD)
}

/// White on purple: chips and whatever is selected.
#[must_use]
pub const fn selected() -> Style {
    bold(FG).bg(PURPLE)
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;

    use super::*;

    #[test]
    fn text_is_readable() {
        let light = |color| {
            let Color::Rgb(r, g, b) = color else {
                panic!("{color} is not part of the palette")
            };
            let linear = |v: u8| (f32::from(v) / 255.0).powf(2.2);
            0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
        };
        let contrast = |a, b| (light(a) + 0.05) / (light(b) + 0.05);
        for color in [FG, MUTED, LILAC, OK, WARN, ERR] {
            assert!(contrast(color, BLACK) > 4.5, "{color}");
        }
        assert!(contrast(FG, PURPLE) > 4.5);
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
    fn frames_are_rewritten_for_the_terminal() {
        let mut frame = Buffer::empty(Rect::new(0, 0, 3, 1));
        frame.set_string(0, 0, "a", ink(MUTED).bg(BLACK));
        frame.set_string(1, 0, "b", selected());
        let mut same = frame.clone();
        Depth::True.apply(&mut same);
        assert_eq!(same, frame);
        let mut indexed = frame.clone();
        Depth::Ansi256.apply(&mut indexed);
        assert_eq!(indexed[(0, 0)].fg, Color::Indexed(247));
        assert_eq!(indexed[(1, 0)].bg, Color::Indexed(55));
        assert_eq!(indexed[(2, 0)].fg, Color::Reset);
        Depth::Mono.apply(&mut frame);
        assert!(
            frame
                .content
                .iter()
                .all(|c| (c.fg, c.bg) == (Color::Reset, Color::Reset))
        );
        assert!(frame[(0, 0)].modifier.contains(Modifier::DIM));
        assert!(frame[(1, 0)].modifier.contains(Modifier::REVERSED));
    }
}
