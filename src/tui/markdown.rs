//! Just enough markdown for agent replies. Works line by line, so half-streamed text is fine.

use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

use super::{
    text::{Fold, wrap},
    theme::{FG, MUTED, PURPLE, bold, ink},
};

/// Lines longer than this are data, not prose, and are not searched for marks.
const MAX_INLINE: usize = 8192;

/// Renders already cleaned text to lines of at most `width` cells.
#[must_use]
pub fn render(text: &str, width: usize) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut fence: Option<Fence> = None;
    for raw in text.trim_end().lines() {
        let body = raw.trim_start();
        if let Some(open) = &fence {
            if body.starts_with(&open.marker) && body.trim_end().trim_matches('`').is_empty() {
                fence = None;
            } else {
                out.extend(code_line(raw, &open.lang, width));
            }
        } else if let Some(open) = Fence::open(body) {
            if !open.lang.is_empty() {
                let label = Span::styled(open.lang.clone(), ink(MUTED));
                out.extend(wrap(&[label], width, &[gutter()], &[], Fold::Anywhere));
            }
            fence = Some(open);
        } else {
            out.extend(prose(raw, width));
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

fn gutter() -> Span<'static> {
    Span::styled("│ ", ink(MUTED))
}

fn code_line(raw: &str, lang: &str, width: usize) -> Vec<Line<'static>> {
    let spans = if lang == "diff" {
        vec![diff_line(raw)]
    } else {
        highlight(raw)
    };
    wrap(&spans, width, &[gutter()], &[gutter()], Fold::Anywhere)
}

/// One line of a unified diff: additions bright, the rest quiet, hunks in the accent.
#[must_use]
pub fn diff_line(raw: &str) -> Span<'static> {
    let color = match raw.as_bytes().first() {
        Some(b'+') => FG,
        Some(b'@') => PURPLE,
        _ => MUTED,
    };
    Span::styled(raw.to_string(), ink(color))
}

fn prose(raw: &str, width: usize) -> Vec<Line<'static>> {
    let body = raw.trim_start();
    let pad = Span::raw(" ".repeat((raw.len() - body.len()).min(12)));
    let base = ink(FG);
    let line = |first: Vec<Span<'static>>, text: &str, style: Style| {
        let size: usize = first.iter().map(Span::width).sum();
        let rest = [Span::raw(" ".repeat(size))];
        wrap(&inline(text, style), width, &first, &rest, Fold::Words)
    };
    if body.is_empty() {
        return vec![Line::default()];
    }
    if let Some(title) = heading(body) {
        return line(vec![], title, bold(PURPLE));
    }
    if is_rule(body) {
        return vec![Line::styled("─".repeat(width), ink(MUTED))];
    }
    if let Some(quote) = body.strip_prefix('>') {
        let spans = inline(quote.trim_start(), ink(MUTED));
        return wrap(&spans, width, &[gutter()], &[gutter()], Fold::Words);
    }
    if let Some((mark, rest)) = bullet(body) {
        let mark = Span::styled(mark, ink(MUTED));
        return line(vec![pad, mark], rest, base);
    }
    if body.starts_with('|') {
        return wrap(&inline(raw, base), width, &[], &[], Fold::Anywhere);
    }
    line(vec![pad], body, base)
}

fn heading(line: &str) -> Option<&str> {
    let title = line.trim_start_matches('#');
    ((1..=6).contains(&(line.len() - title.len())) && title.starts_with(' ')).then(|| title.trim())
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
fn inline(text: &str, base: Style) -> Vec<Span<'static>> {
    if text.len() > MAX_INLINE {
        return vec![Span::styled(text.to_string(), base)];
    }
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if let Some((spans, used)) = marked(rest, &plain, base) {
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

fn marked(rest: &str, before: &str, base: Style) -> Option<(Vec<Span<'static>>, usize)> {
    let between = |open: &str, close: &str| {
        let body = rest.strip_prefix(open)?;
        let end = body.find(close)?;
        (end > 0).then(|| (&body[..end], open.len() + end + close.len()))
    };
    let ticks = "`".repeat(rest.len() - rest.trim_start_matches('`').len());
    if !ticks.is_empty()
        && let Some((code, used)) = between(&ticks, &ticks)
    {
        return Some((vec![Span::styled(code.to_string(), ink(PURPLE))], used));
    }
    if let Some((strong, used)) = between("**", "**") {
        return Some((inline(strong, base.add_modifier(Modifier::BOLD)), used));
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
            spans.push(Span::styled(format!(" ({url})"), ink(MUTED)));
        }
        return Some((spans, used + end + 1));
    }
    None
}

/// Quiet comments and accented keywords, for any language.
fn highlight(raw: &str) -> Vec<Span<'static>> {
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut rest = raw;
    while let Some(c) = rest.chars().next() {
        let fresh = raw[..raw.len() - rest.len()].trim().is_empty();
        if rest.starts_with("//") || (c == '#' && (fresh || rest.starts_with("# "))) {
            out.push(Span::styled(rest.to_string(), ink(MUTED)));
            break;
        }
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let (len, color) = if c == '"' || c == '\'' {
            // Quoted text is skipped whole, so `"https://"` does not start a comment.
            (rest[1..].find(c).map_or(1, |end| end + 2), FG)
        } else if word(c) {
            let len = rest.find(|c| !word(c)).unwrap_or(rest.len());
            let keyword = KEYWORDS.split(' ').any(|k| k == &rest[..len]);
            (len, if keyword { PURPLE } else { FG })
        } else {
            (c.len_utf8(), FG)
        };
        out.push(Span::styled(rest[..len].to_string(), ink(color)));
        rest = &rest[len..];
    }
    out
}

const KEYWORDS: &str = "as async await break case catch class const continue def do elif else enum except export \
    extends false finally fn for from func function if impl import in interface let loop match \
    mod mut new nil None null package pass pub raise return self Self static struct super \
    switch this throw trait true True False try type undefined use var void where while with \
    yield";

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str, width: usize) -> Vec<String> {
        render(text, width)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    fn style_of(text: &str, part: &str) -> Style {
        render(text, 80)
            .iter()
            .flat_map(|line| line.spans.clone())
            .find(|span| span.content.contains(part))
            .unwrap_or_else(|| panic!("no span {part:?}"))
            .style
    }

    #[test]
    fn blocks_get_their_marks() {
        let text = "# Big\n## Small\n\n- one\n  * two\n1. first\n- [ ] open\n- [x] done\n> said\n---\n| a | b |";
        assert_eq!(
            plain(text, 12),
            [
                "Big",
                "Small",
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
        assert_eq!(style_of(text, "code").fg, Some(PURPLE));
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
                "│ rust",
                "│ fn main() {",
                "│     let x = 42; // jawaban",
                "│ }",
                "after"
            ]
        );
        assert_eq!(style_of(text, "fn").fg, Some(PURPLE));
        assert_eq!(style_of(text, "main").fg, Some(FG));
        assert_eq!(style_of(text, "// jawaban").fg, Some(MUTED));
    }

    #[test]
    fn unfinished_and_nested_fences() {
        assert_eq!(plain("```\nhalf \"way", 20), ["│ half \"way"]);
        assert_eq!(
            plain("````md\n```\nx\n```\n````\ndone", 20),
            ["│ md", "│ ```", "│ x", "│ ```", "done"]
        );
        assert_eq!(plain("```inline``` text", 20), ["inline text"]);
    }

    #[test]
    fn strings_and_hash_comments() {
        let text = "```sh\n# note\necho 'hi' #1 \"http://é\"\n```";
        assert_eq!(style_of(text, "# note").fg, Some(MUTED));
        assert_eq!(style_of(text, "\"http://é\"").fg, Some(FG));
        assert_eq!(plain(text, 40)[2], "│ echo 'hi' #1 \"http://é\"");
    }

    #[test]
    fn diffs_make_additions_stand_out() {
        let text = "```diff\n@@ -1 +1 @@\n-old\n+new\n same\n```";
        for (part, color) in [
            ("@@ -1 +1 @@", PURPLE),
            ("-old", MUTED),
            ("+new", FG),
            (" same", MUTED),
        ] {
            assert_eq!(style_of(text, part).fg, Some(color), "{part}");
        }
    }

    #[test]
    fn every_width_fits() {
        let text = "# Title here\n\nsome *words* to fold\n- item one\n```rs\nlet long_name = 1;\n```\n> q\n---";
        for width in 2..40 {
            let lines = render(text, width);
            assert!(lines.iter().all(|line| line.width() <= width), "{width}");
        }
        assert!(!render(text, 0).is_empty());
    }
}
