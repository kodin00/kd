//! Making untrusted text safe to draw, and folding it into lines.

use std::{ops::Range, time::Duration};

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::Style,
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

const TAB: usize = 4;
/// An escape string longer than this is treated as text, so a stray introducer cannot hide a page.
const MAX_ESCAPE: usize = 4096;

/// Strips terminal escape sequences, control characters and invisible direction marks, and
/// expands tabs. Only `\n` survives.
#[must_use]
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut column = 0;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        match c {
            '\n' => {
                out.push(c);
                column = 0;
            }
            '\t' => {
                let pad = TAB - column % TAB;
                out.extend(std::iter::repeat_n(' ', pad));
                column += pad;
            }
            '\x1b' => rest = skip_escape(rest),
            '\u{9b}' => rest = skip_csi(rest),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => rest = skip_string(rest),
            c if hidden(c) => {}
            c => {
                out.push(c);
                column += 1;
            }
        }
    }
    out
}

/// [`clean`] folded onto one line.
#[must_use]
pub fn one_line(text: &str) -> String {
    clean(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Spells out everything [`clean`] would drop. For text the user has to judge before saying yes.
#[must_use]
pub fn reveal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.replace("\r\n", "\n").chars() {
        match c {
            '\n' => out.push(c),
            '\t' => out.push_str("    "),
            c if hidden(c) || matches!(c, '\u{200c}' | '\u{200d}') => {
                out.push_str(&format!("<U+{:04X}>", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

/// Characters that are invisible or reorder what is around them.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{ad}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{180e}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}'
            | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

fn skip_escape(rest: &str) -> &str {
    match rest.as_bytes().first() {
        Some(b'[') => skip_csi(&rest[1..]),
        Some(b']' | b'P' | b'X' | b'^' | b'_') => skip_string(&rest[1..]),
        // nF sequences such as `ESC ( B`, then the two byte ones.
        Some(b' '..=b'/') => {
            let body = rest.trim_start_matches(|c| (' '..='/').contains(&c));
            strip_final(body, '0'..='~')
        }
        _ => strip_final(rest, '0'..='~'),
    }
}

fn skip_csi(rest: &str) -> &str {
    let rest = rest.trim_start_matches(|c| ('0'..='?').contains(&c));
    let rest = rest.trim_start_matches(|c| (' '..='/').contains(&c));
    strip_final(rest, '@'..='~')
}

fn strip_final(rest: &str, finals: std::ops::RangeInclusive<char>) -> &str {
    rest.strip_prefix(|c| finals.contains(&c)).unwrap_or(rest)
}

fn skip_string(rest: &str) -> &str {
    for (at, c) in rest.char_indices().take_while(|(at, _)| *at < MAX_ESCAPE) {
        match c {
            '\x07' | '\u{9c}' => return &rest[at + c.len_utf8()..],
            '\x1b' if rest[at + 1..].starts_with('\\') => return &rest[at + 2..],
            _ => {}
        }
    }
    rest
}

/// Cells a string takes up.
#[must_use]
pub fn width(text: &str) -> usize {
    text.width()
}

/// The user-perceived characters of a string without control characters.
pub fn graphemes(text: &str) -> Vec<String> {
    Span::raw(text)
        .styled_graphemes(Style::new())
        .map(|g| g.symbol.to_string())
        .collect()
}

/// Cuts a single line to `max` cells, marking the cut.
#[must_use]
pub fn truncate(text: &str, max: usize) -> String {
    if width(text) <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 1;
    for g in graphemes(text) {
        used += width(&g);
        if used > max {
            break;
        }
        out.push_str(&g);
    }
    if max > 0 {
        out.push('…');
    }
    out
}

/// `0:07`, `12:30` or `1:02:03`.
#[must_use]
pub fn clock(time: Duration) -> String {
    let s = time.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// `950`, `12.3k` or `4.5M`.
#[must_use]
pub fn count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..999_950 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// How [`wrap`] folds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fold {
    /// At spaces when there are any.
    Words,
    /// Wherever the line is full. Never drops a character.
    Anywhere,
}

/// Folds styled text to `width` cells. The first line starts with `first`, the others with `rest`.
#[must_use]
pub fn wrap(
    spans: &[Span<'static>],
    width: usize,
    first: &[Span<'static>],
    rest: &[Span<'static>],
    fold: Fold,
) -> Vec<Line<'static>> {
    let size = |spans: &[Span]| spans.iter().map(Span::width).sum::<usize>();
    let indent = size(first).max(size(rest));
    let (first, rest, room) = if indent < width {
        (first, rest, width - indent)
    } else {
        (&[][..], &[][..], width.max(1))
    };
    let cells: Vec<(&str, Style, usize)> = spans
        .iter()
        .flat_map(|span| span.styled_graphemes(Style::new()))
        .map(|g| (g.symbol, g.style, UnicodeWidthStr::width(g.symbol)))
        .collect();
    let widths: Vec<usize> = cells.iter().map(|c| c.2).collect();
    let space = |i: usize| cells[i].0 == " ";
    fold_ranges(&widths, room, fold, space)
        .into_iter()
        .enumerate()
        .map(|(n, range)| {
            let mut line = if n == 0 { first } else { rest }.to_vec();
            let indent = line.len();
            for (symbol, style, _) in &cells[range] {
                match line[indent..].last_mut() {
                    Some(last) if last.style == *style => last.content.to_mut().push_str(symbol),
                    _ => line.push(Span::styled((*symbol).to_string(), *style)),
                }
            }
            Line::from(line)
        })
        .collect()
}

fn fold_ranges(
    widths: &[usize],
    room: usize,
    fold: Fold,
    space: impl Fn(usize) -> bool,
) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let (mut start, mut at, mut used) = (0, 0, 0);
    let mut gap = None;
    while at < widths.len() {
        if used + widths[at] > room && at > start {
            if fold == Fold::Words && space(at) {
                out.push(start..at);
                at += 1;
                start = at;
                used = 0;
            } else {
                let cut = gap.filter(|_| fold == Fold::Words).unwrap_or(at);
                out.push(start..cut);
                start = cut;
                used = widths[start..at].iter().sum();
            }
            gap = None;
            continue;
        }
        used += widths[at];
        at += 1;
        if space(at - 1) {
            gap = Some(at);
        }
    }
    out.push(start..widths.len());
    out
}

/// Draws one line inside `clip`. Anything outside is dropped, so callers need no bounds checks.
pub fn put(buf: &mut Buffer, clip: Rect, x: u16, y: u16, line: &Line) {
    let clip = clip.intersection(buf.area);
    if clip.contains((x, y).into()) {
        buf.set_line(x, y, line, clip.right() - x);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folded(text: &str, width: usize, fold: Fold) -> Vec<String> {
        wrap(&[Span::raw(text.to_string())], width, &[], &[], fold)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn escape_sequences_are_stripped() {
        for (raw, want) in [
            ("\x1b[31mred\x1b[0m", "red"),
            ("\x1b[?1049h\x1b[2Jx", "x"),
            ("\x1b]0;pwned\x07title", "title"),
            ("\x1b]52;c;ZXZpbA==\x1b\\copy", "copy"),
            ("\x1bPq#0\x1b\\sixel", "sixel"),
            ("\x1b(Bascii \x1bMup \x1b7save", "ascii up save"),
            ("\u{9b}2Jc1", "c1"),
            ("\u{9d}0;x\u{9c}osc", "osc"),
            ("bell\x07 back\x08space\x7f", "bell backspace"),
            ("safe\rEVIL", "safeEVIL"),
            ("a\u{202e}b\u{200b}c\u{2066}d", "abcd"),
            ("dangling \x1b", "dangling "),
            ("\x1b]never closed\nnext", "never closed\nnext"),
            ("\x1b[31", ""),
            ("sepeda 🚲 é", "sepeda 🚲 é"),
        ] {
            let got = clean(raw);
            assert_eq!(got, want, "{raw:?}");
            assert!(!got.chars().any(|c| c.is_control() && c != '\n'));
        }
    }

    #[test]
    fn a_long_unclosed_escape_does_not_hide_text() {
        let text = format!("\x1b]{}\x07tail", "x".repeat(MAX_ESCAPE + 10));
        assert!(clean(&text).starts_with("xxx"));
    }

    #[test]
    fn tabs_expand_to_stops() {
        assert_eq!(clean("a\tb\n\tc"), "a   b\n    c");
        assert_eq!(one_line("  a\t\n b  "), "a b");
    }

    #[test]
    fn reveal_hides_nothing() {
        assert_eq!(
            reveal("rm\x1b[2K -rf\u{202e}\u{200d}\r\n\tx\r"),
            "rm<U+001B>[2K -rf<U+202E><U+200D>\n    x<U+000D>"
        );
    }

    #[test]
    fn words_fold_at_spaces() {
        assert_eq!(folded("gas pol aja", 7, Fold::Words), ["gas pol", "aja"]);
        assert_eq!(folded("gas polaja", 7, Fold::Words), ["gas ", "polaja"]);
        assert_eq!(folded("abcdefgh", 3, Fold::Words), ["abc", "def", "gh"]);
        assert_eq!(folded("", 3, Fold::Words), [""]);
    }

    #[test]
    fn folding_anywhere_loses_nothing() {
        let text = "a  b   cdef    g";
        for width in 0..20 {
            assert_eq!(folded(text, width, Fold::Anywhere).concat(), text);
        }
    }

    #[test]
    fn wide_characters_never_loop() {
        assert_eq!(folded("日本", 1, Fold::Words), ["日", "本"]);
        assert_eq!(folded("日本語", 4, Fold::Words), ["日本", "語"]);
    }

    #[test]
    fn indents_apply_and_give_way_when_too_wide() {
        let lines = |width| -> Vec<String> {
            wrap(
                &[Span::raw("aaa bbb")],
                width,
                &[Span::raw("• ")],
                &[Span::raw("  ")],
                Fold::Words,
            )
            .iter()
            .map(ToString::to_string)
            .collect()
        };
        assert_eq!(lines(6), ["• aaa ", "  bbb"]);
        assert_eq!(lines(2), ["aa", "a ", "bb", "b"]);
    }

    #[test]
    fn truncation_marks_the_cut() {
        assert_eq!(truncate("kerjain", 7), "kerjain");
        assert_eq!(truncate("kerjain", 4), "ker…");
        assert_eq!(truncate("日本語", 4), "日…");
        assert_eq!(truncate("x", 0), "");
    }

    #[test]
    fn times_and_counts_are_short() {
        let secs = |s| clock(Duration::from_secs(s));
        assert_eq!(
            [secs(7), secs(750), secs(3723)],
            ["0:07", "12:30", "1:02:03"]
        );
        assert_eq!(
            [950, 12_345, 999_999, 4_500_000].map(count),
            ["950", "12.3k", "1.0M", "4.5M"]
        );
    }

    #[test]
    fn put_ignores_points_outside() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 3, 1));
        put(&mut buf, Rect::new(0, 0, 9, 9), 1, 0, &Line::from("long"));
        put(&mut buf, Rect::new(0, 0, 9, 9), 5, 5, &Line::from("x"));
        assert_eq!(buf, {
            let mut want = Buffer::empty(Rect::new(0, 0, 3, 1));
            want.set_string(1, 0, "lo", Style::new());
            want
        });
    }
}
