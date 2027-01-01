//! Just enough markdown for agent replies. Works line by line, so half-streamed text is fine.

use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

use super::{
    text::{Fold, wrap},
    theme::{Rgb, Theme, ink},
};

/// Lines longer than this are data, not prose, and are not searched for marks.
const MAX_INLINE: usize = 8192;

/// Renders already cleaned text to lines of at most `width` cells.
#[must_use]
pub fn render(text: &str, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut fence: Option<Fence> = None;
    for raw in text.trim_end().lines() {
        let body = raw.trim_start();
        if let Some(open) = &fence {
            if body.starts_with(&open.marker) && body.trim_end().trim_matches('`').is_empty() {
                fence = None;
            } else {
                out.extend(code_line(raw, &open.lang, width, theme));
            }
        } else if let Some(open) = Fence::open(body) {
            if !open.lang.is_empty() {
                let label = Span::styled(
                    open.lang.clone(),
                    ink(theme.faint).add_modifier(Modifier::ITALIC),
                );
                let lines = wrap(&[label], width, &[gutter(theme)], &[], Fold::Anywhere);
                out.extend(lines.into_iter().map(|line| line.style(surface(theme))));
            }
            fence = Some(open);
        } else {
            out.extend(prose(raw, width, theme));
        }
    }
    out
}

struct Fence {
    marker: String,
    lang: String,
}

impl Fence {
    fn open(line: &str) -> Option<Self> {
        let ticks = line.len() - line.trim_start_matches('`').len();
        let lang = line[ticks..].trim();
        (ticks >= 3 && !lang.contains('`')).then(|| Self {
            marker: "`".repeat(ticks),
            lang: lang.split_whitespace().next().unwrap_or("").to_string(),
        })
    }
}

fn surface(theme: &Theme) -> Style {
    Style::new().bg(theme.panel.into())
}

fn gutter(theme: &Theme) -> Span<'static> {
    Span::styled("▎ ", ink(theme.sweep[2].mix(theme.bg, 0.35)))
}

fn code_line(raw: &str, lang: &str, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let bar = [gutter(theme)];
    let spans = if lang == "diff" {
        vec![diff_line(raw, theme)]
    } else {
        highlight(raw, theme)
    };
    wrap(&spans, width, &bar, &bar, Fold::Anywhere)
        .into_iter()
        .map(|line| line.style(surface(theme)))
        .collect()
}

/// Colours one line of a unified diff.
#[must_use]
pub fn diff_line(raw: &str, theme: &Theme) -> Span<'static> {
    let color = match raw.as_bytes() {
        [b'+', b'+', b'+', ..] | [b'-', b'-', b'-', ..] => theme.fg,
        [b'+', ..] => theme.ok,
        [b'-', ..] => theme.err,
        [b'@', b'@', ..] => theme.sweep[2],
        _ => theme.muted,
    };
    Span::styled(raw.to_string(), ink(color))
}

fn prose(raw: &str, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let body = raw.trim_start();
    let pad = Span::raw(" ".repeat((raw.len() - body.len()).min(12)));
    let base = ink(theme.fg);
    let line = |first: Vec<Span<'static>>, text: &str, style: Style| {
        let size: usize = first.iter().map(Span::width).sum();
        let rest = [Span::raw(" ".repeat(size))];
        wrap(
            &inline(text, style, theme),
            width,
            &first,
            &rest,
            Fold::Words,
        )
    };
    if body.is_empty() {
        return vec![Line::default()];
    }
    if let Some((level, title)) = heading(body) {
        let color = theme.sweep(level as f32 * 0.22);
        let mark = Span::styled(if level == 0 { "◢◤ " } else { "◢ " }, ink(color));
        return line(vec![mark], title, ink(color).add_modifier(Modifier::BOLD));
    }
    if is_rule(body) {
        return vec![Line::styled("─".repeat(width), ink(theme.line))];
    }
    if let Some(quote) = body.strip_prefix('>') {
        let bar = [Span::styled("│ ", ink(theme.faint))];
        let style = ink(theme.muted).add_modifier(Modifier::ITALIC);
        let spans = inline(quote.trim_start(), style, theme);
        return wrap(&spans, width, &bar, &bar, Fold::Words);
    }
    if let Some((mark, rest)) = bullet(body) {
        let mark = Span::styled(mark, ink(theme.sweep[1]));
        return line(vec![pad, mark], rest, base);
    }
    if body.starts_with('|') {
        return wrap(&inline(raw, base, theme), width, &[], &[], Fold::Anywhere);
    }
    line(vec![pad], body, base)
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let title = line.trim_start_matches('#');
    let level = line.len() - title.len();
    ((1..=6).contains(&level) && title.starts_with(' ')).then(|| (level - 1, title.trim()))
}

fn is_rule(line: &str) -> bool {
    line.len() >= 3
        && ['-', '*', '_']
            .iter()
            .any(|c| line.chars().all(|x| x == *c))
}

fn bullet(line: &str) -> Option<(String, &str)> {
    for mark in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(mark) {
            return Some(match rest.split_at_checked(4) {
                Some(("[ ] ", rest)) => ("☐ ".into(), rest),
                Some(("[x] " | "[X] ", rest)) => ("☑ ".into(), rest),
                _ => ("• ".into(), rest),
            });
        }
    }
    let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let rest = line[digits..]
        .strip_prefix(". ")
        .or_else(|| line[digits..].strip_prefix(") "))?;
    (1..=4)
        .contains(&digits)
        .then(|| (format!("{}. ", &line[..digits]), rest))
}

/// Bold, italic, code and links. Unclosed marks stay as typed.
fn inline(text: &str, base: Style, theme: &Theme) -> Vec<Span<'static>> {
    if text.len() > MAX_INLINE {
        return vec![Span::styled(text.to_string(), base)];
    }
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if let Some((spans, used)) = marked(rest, &plain, base, theme) {
            if !plain.is_empty() {
                out.push(Span::styled(std::mem::take(&mut plain), base));
            }
            out.extend(spans);
            rest = &rest[used..];
            continue;
        }
        plain.push(c);
        rest = &rest[c.len_utf8()..];
    }
    if !plain.is_empty() {
        out.push(Span::styled(plain, base));
    }
    out
}

fn marked(
    rest: &str,
    before: &str,
    base: Style,
    theme: &Theme,
) -> Option<(Vec<Span<'static>>, usize)> {
    let between = |open: &str, close: &str| {
        let body = rest.strip_prefix(open)?;
        let end = body.find(close)?;
        (end > 0).then(|| (&body[..end], open.len() + end + close.len()))
    };
    let ticks = "`".repeat(rest.len() - rest.trim_start_matches('`').len());
    if !ticks.is_empty()
        && let Some((code, used)) = between(&ticks, &ticks)
    {
        let style = ink(theme.sweep[2].mix(theme.fg, 0.25)).bg(theme.raised.into());
        return Some((vec![Span::styled(code.to_string(), style)], used));
    }
    if let Some((bold, used)) = between("**", "**") {
        return Some((inline(bold, base.add_modifier(Modifier::BOLD), theme), used));
    }
    // `2 * 3 * 4` is arithmetic, not emphasis.
    if let Some((italic, used)) = between("*", "*")
        && !italic.starts_with([' ', '*'])
        && !italic.ends_with(' ')
    {
        let style = base.add_modifier(Modifier::ITALIC);
        return Some((vec![Span::styled(italic.to_string(), style)], used));
    }
    if !before.ends_with('!')
        && let Some((label, used)) = between("[", "](")
        && let Some(end) = rest[used..].find(')')
    {
        // The address is always shown, so a label cannot pretend to be another place.
        let url = &rest[used..used + end];
        let mut spans = vec![Span::styled(
            label.to_string(),
            base.add_modifier(Modifier::UNDERLINED),
        )];
        if url != label {
            spans.push(Span::styled(format!(" ({url})"), ink(theme.faint)));
        }
        return Some((spans, used + end + 1));
    }
    None
}

/// Language-agnostic colouring: strings, numbers, comments and the keywords most languages share.
fn highlight(raw: &str, theme: &Theme) -> Vec<Span<'static>> {
    let comment = ink(theme.faint).add_modifier(Modifier::ITALIC);
    let soft = |color: Rgb| ink(color.mix(theme.fg, 0.2));
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut rest = raw;
    while let Some(c) = rest.chars().next() {
        let fresh = out.is_empty() || out.iter().all(|s| s.content.trim().is_empty());
        if rest.starts_with("//") || (c == '#' && (fresh || rest.starts_with("# "))) {
            out.push(Span::styled(rest.to_string(), comment));
            break;
        }
        let (len, style) = if c == '"' || c == '\'' {
            match rest[1..].find(c) {
                Some(end) => (end + 2, soft(theme.ok)),
                None => (1, ink(theme.fg)),
            }
        } else if c.is_alphanumeric() || c == '_' {
            let len = rest
                .find(|c: char| !c.is_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            let word = &rest[..len];
            let style = if c.is_ascii_digit() {
                soft(theme.sweep[1])
            } else if KEYWORDS.contains(&word) {
                soft(theme.sweep[0]).add_modifier(Modifier::BOLD)
            } else if rest[len..].starts_with(['(', '!']) {
                soft(theme.sweep[2])
            } else {
                ink(theme.fg)
            };
            (len, style)
        } else {
            let len = rest
                .find(|c: char| c.is_alphanumeric() || matches!(c, '_' | '"' | '\'' | '/' | '#'))
                .filter(|len| *len > 0)
                .unwrap_or(c.len_utf8());
            (len, ink(theme.muted))
        };
        out.push(Span::styled(rest[..len].to_string(), style));
        rest = &rest[len..];
    }
    out
}

const KEYWORDS: &[&str] = &[
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "def",
    "do",
    "elif",
    "else",
    "enum",
    "except",
    "export",
    "extends",
    "false",
    "finally",
    "fn",
    "for",
    "from",
    "func",
    "function",
    "if",
    "impl",
    "import",
    "in",
    "interface",
    "let",
    "loop",
    "match",
    "mod",
    "mut",
    "new",
    "nil",
    "None",
    "null",
    "package",
    "pass",
    "pub",
    "raise",
    "return",
    "self",
    "Self",
    "static",
    "struct",
    "super",
    "switch",
    "this",
    "throw",
    "trait",
    "true",
    "True",
    "False",
    "try",
    "type",
    "undefined",
    "use",
    "var",
    "void",
    "where",
    "while",
    "with",
    "yield",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn theme() -> Theme {
        Theme::named("")
    }

    fn plain(text: &str, width: usize) -> Vec<String> {
        render(text, width, &theme())
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    fn style_of(text: &str, part: &str) -> Style {
        render(text, 80, &theme())
            .iter()
            .flat_map(|line| line.spans.clone())
            .find(|span| span.content == part)
            .unwrap_or_else(|| panic!("no span {part:?}"))
            .style
    }

    #[test]
    fn blocks_get_their_marks() {
        let text = "# Big\n## Small\n\n- one\n  * two\n1. first\n- [ ] open\n- [x] done\n> said\n---\n| a | b |";
        assert_eq!(
            plain(text, 12),
            [
                "◢◤ Big",
                "◢ Small",
                "",
                "• one",
                "  • two",
                "1. first",
                "☐ open",
                "☑ done",
                "│ said",
                "────────────",
                "| a | b |",
            ]
        );
    }

    #[test]
    fn list_items_hang() {
        assert_eq!(plain("- gas pol aja", 9), ["• gas pol", "  aja"]);
    }

    #[test]
    fn inline_styles() {
        let text = "a **bold** and *slanted* `code` [docs](https://kd.dev) 2 * 3 * 4 **open";
        let bold = style_of(text, "bold");
        assert!(bold.add_modifier.contains(Modifier::BOLD));
        assert!(
            style_of(text, "slanted")
                .add_modifier
                .contains(Modifier::ITALIC)
        );
        assert_eq!(style_of(text, "code").bg, Some(theme().raised.into()));
        assert_eq!(
            plain(text, 90),
            ["a bold and slanted code docs (https://kd.dev) 2 * 3 * 4 **open"]
        );
        assert_eq!(
            plain("[https://a.b](https://a.b) ![x](y)", 90),
            ["https://a.b ![x](y)"]
        );
    }

    #[test]
    fn huge_lines_stay_plain() {
        let text = format!("**x** {}", "[".repeat(MAX_INLINE));
        assert!(plain(&text, 80)[0].starts_with("**x**"));
    }

    #[test]
    fn code_keeps_its_shape_and_gets_a_gutter() {
        let text = "```rust\nfn main() {\n    let x = 42; // jawaban\n}\n```\nafter";
        assert_eq!(
            plain(text, 40),
            [
                "▎ rust",
                "▎ fn main() {",
                "▎     let x = 42; // jawaban",
                "▎ }",
                "after"
            ]
        );
        assert!(style_of(text, "fn").add_modifier.contains(Modifier::BOLD));
        assert_ne!(style_of(text, "main").fg, style_of(text, "x").fg);
        assert_ne!(style_of(text, "42").fg, style_of(text, "x").fg);
        assert!(
            style_of(text, "// jawaban")
                .add_modifier
                .contains(Modifier::ITALIC)
        );
    }

    #[test]
    fn unfinished_and_nested_fences() {
        assert_eq!(plain("```\nhalf \"way", 20), ["▎ half \"way"]);
        assert_eq!(
            plain("````md\n```\nx\n```\n````\ndone", 20),
            ["▎ md", "▎ ```", "▎ x", "▎ ```", "done"]
        );
        assert_eq!(plain("```inline``` text", 20), ["inline text"]);
    }

    #[test]
    fn strings_and_hash_comments() {
        let text = "```sh\n# note\necho 'hi' #1 \"é\"\n```";
        assert!(
            style_of(text, "# note")
                .add_modifier
                .contains(Modifier::ITALIC)
        );
        assert_ne!(style_of(text, "'hi'").fg, style_of(text, "echo").fg);
        assert_eq!(plain(text, 40)[2], "▎ echo 'hi' #1 \"é\"");
    }

    #[test]
    fn diffs_are_coloured() {
        let text = "```diff\n--- a\n+++ b\n@@ -1 +1 @@\n-old\n+new\n same\n```";
        assert_eq!(style_of(text, "+new").fg, Some(theme().ok.into()));
        assert_eq!(style_of(text, "-old").fg, Some(theme().err.into()));
        assert_eq!(style_of(text, " same").fg, Some(theme().muted.into()));
        assert_eq!(style_of(text, "+++ b").fg, Some(theme().fg.into()));
        assert_eq!(
            style_of(text, "@@ -1 +1 @@").fg,
            Some(theme().sweep[2].into())
        );
    }

    #[test]
    fn every_width_fits() {
        let text = "# Title here\n\nsome *words* to fold\n- item one\n```rs\nlet long_name = 1;\n```\n> q\n---";
        for width in 2..40 {
            let lines = render(text, width, &theme());
            assert!(lines.iter().all(|line| line.width() <= width), "{width}");
        }
        assert!(!render(text, 0, &theme()).is_empty());
    }
}
