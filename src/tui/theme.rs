//! The one look: the terminal's own colours with purple. Everything is drawn in truecolor, then
//! the finished frame is brought down to what the terminal can show.
//!
//! The background is never painted, so every colour here has to read on black and on white.

use ratatui::{
    buffer::Buffer,
    style::{Color, Modifier, Style},
};

/// Ordinary text, in whatever colour the terminal uses for it.
pub const FG: Color = Color::Reset;
/// Secondary text and rules.
pub const MUTED: Color = Color::Rgb(134, 134, 134);
/// The accent.
pub const PURPLE: Color = Color::Rgb(139, 92, 246);
/// Done.
pub const OK: Color = Color::Rgb(31, 157, 85);
/// Needs attention.
pub const WARN: Color = Color::Rgb(194, 102, 12);
/// Failed.
pub const ERR: Color = Color::Rgb(229, 72, 77);
/// The selected row of a list, the only thing with a background.
const SELECTED: (Color, Color) = (Color::Rgb(255, 255, 255), Color::Rgb(91, 33, 182));

/// The palette's closest entries in the fixed part of the 256 colours.
const INDEXED: [(Color, u8); 7] = [
    (MUTED, 102),
    (PURPLE, 99),
    (OK, 35),
    (WARN, 166),
    (ERR, 167),
    (SELECTED.0, 231),
    (SELECTED.1, 55),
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
            // Without colour, the selection is reverse video and quiet text is dim.
            if cell.bg != Color::Reset {
                cell.modifier |= Modifier::REVERSED;
            } else if cell.fg == MUTED {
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

/// The selected row of a list.
#[must_use]
pub const fn selected() -> Style {
    Style::new().fg(SELECTED.0).bg(SELECTED.1)
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;

    use super::*;

    #[test]
    fn colours_read_on_dark_and_on_light_terminals() {
        let light = |color| {
            let Color::Rgb(r, g, b) = color else {
                panic!("{color} is not part of the palette")
            };
            let linear = |v: u8| (f32::from(v) / 255.0).powf(2.2);
            0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
        };
        let contrast = |a, b| {
            let (a, b) = (light(a) + 0.05, light(b) + 0.05);
            a.max(b) / a.min(b)
        };
        for color in [MUTED, PURPLE, OK, WARN, ERR] {
            for ground in [Color::Rgb(0, 0, 0), Color::Rgb(255, 255, 255)] {
                assert!(contrast(color, ground) > 3.4, "{color} on {ground}");
            }
        }
        assert!(contrast(SELECTED.0, SELECTED.1) > 7.0);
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
        frame.set_string(0, 0, "a", ink(MUTED));
        frame.set_string(1, 0, "b", selected());
        let mut same = frame.clone();
        Depth::True.apply(&mut same);
        assert_eq!(same, frame);
        let mut indexed = frame.clone();
        Depth::Ansi256.apply(&mut indexed);
        assert_eq!(indexed[(0, 0)].fg, Color::Indexed(102));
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
