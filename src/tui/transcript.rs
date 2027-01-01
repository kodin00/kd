//! The conversation pane: folds a lane's blocks into lines and draws the visible ones.

use std::{rc::Rc, time::Instant};

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
};

use crate::config::ProviderId;

use super::{
    board::{spinner, tool_glyph, verdict},
    markdown,
    state::{App, CacheKey, Entry, Item, Lane, Scroll},
    text::{Fold, clean, clock, one_line, put, truncate, width, wrap},
    theme::{Theme, glyph, ink},
};

/// Prose wider than this is hard to read.
const MAX_WIDTH: usize = 110;
/// Lines of a worker's report shown in the mandor's transcript.
const MAX_REPORT: usize = 12;

/// Draws a lane's transcript, keeping the tail in view unless scrolled up.
pub fn draw(app: &App, lane: &Lane, area: Rect, buf: &mut Buffer, now: Instant) {
    let wide = usize::from(area.width.saturating_sub(1)).min(MAX_WIDTH);
    let mut blocks: Vec<Rc<Vec<Line<'static>>>> = Vec::with_capacity(lane.entries.len() * 2);
    let blank = Rc::new(vec![Line::default()]);
    let mut before: Option<&Item> = None;
    for entry in &lane.entries {
        if gap(before, &entry.item) {
            blocks.push(Rc::clone(&blank));
        }
        if speaks(&entry.item) && before.is_none_or(|item| !speaks(item)) {
            blocks.push(Rc::new(vec![speaker(lane, &app.theme)]));
        }
        blocks.push(folded(app, entry, wide, now));
        before = Some(&entry.item);
    }

    let total: usize = blocks.iter().map(|block| block.len()).sum();
    let height = usize::from(area.height);
    let max_top = total.saturating_sub(height);
    let mut view = app.view.get();
    (view.height, view.max_top) = (height, max_top);
    app.view.set(view);
    let top = match lane.scroll {
        Scroll::Follow => max_top,
        Scroll::At(top) => top.min(max_top),
    };

    let visible = blocks.iter().flat_map(|block| block.iter());
    for (y, line) in (area.y..).zip(visible.skip(top).take(height)) {
        buf.set_style(Rect::new(area.x, y, area.width, 1), line.style);
        put(buf, area, area.x, y, line);
    }
    let below = max_top - top;
    if below > 0 {
        let text = format!(" ↓ {below} more, End to follow ");
        let style = ink(app.theme.fg).bg(app.theme.raised.into());
        let x = area.right().saturating_sub(width(&text) as u16 + 1);
        put(
            buf,
            area,
            x.max(area.x),
            area.bottom().saturating_sub(1),
            &Line::styled(text, style),
        );
    }
}

/// Agent output, which gets the speaker's name above it.
const fn speaks(item: &Item) -> bool {
    !matches!(
        item,
        Item::User(_) | Item::Task(_) | Item::Notice(_) | Item::Error(_) | Item::TurnEnd(_)
    )
}

const fn gap(before: Option<&Item>, item: &Item) -> bool {
    !matches!(
        (before, item),
        (None, _) | (Some(Item::Tool { .. }), Item::Tool { .. })
    )
}

fn speaker(lane: &Lane, theme: &Theme) -> Line<'static> {
    let color = theme.provider(lane.provider);
    Line::from(vec![
        Span::styled(format!("{} ", glyph(lane.provider)), ink(color)),
        Span::styled(lane.role.clone(), ink(color).add_modifier(Modifier::BOLD)),
        Span::styled(
            format!("  {}", seat(lane.provider, lane.model.as_deref())),
            ink(theme.faint),
        ),
    ])
}

fn seat(provider: ProviderId, model: Option<&str>) -> String {
    match model {
        Some(model) => format!("{} · {model}", provider.label()),
        None => provider.label().to_string(),
    }
}

/// A block's lines, folded again only when its content, the width or the theme changed.
fn folded(app: &App, entry: &Entry, width: usize, now: Instant) -> Rc<Vec<Line<'static>>> {
    let theme = &app.theme;
    if let Item::Tool { ok: None, .. } = entry.item {
        let mark = Span::styled(spinner(app, now), ink(theme.sweep[1]));
        return Rc::new(vec![tool(&entry.item, mark, width, theme)]);
    }
    let key = CacheKey {
        width,
        theme: theme.name,
        thoughts: app.show_thoughts,
    };
    let mut cache = entry.cache.borrow_mut();
    match &*cache {
        Some((at, lines)) if *at == key => Rc::clone(lines),
        _ => {
            let lines = Rc::new(fold(&entry.item, key, theme));
            *cache = Some((key, Rc::clone(&lines)));
            lines
        }
    }
}

fn fold(item: &Item, key: CacheKey, theme: &Theme) -> Vec<Line<'static>> {
    let width = key.width;
    let bold = |color| ink(color).add_modifier(Modifier::BOLD);
    match item {
        Item::User(text) => prompt(text, width, theme),
        Item::Task(title) => {
            let head = [
                Span::styled("▌ ", ink(theme.sweep[1])),
                Span::styled("job  ", bold(theme.sweep[1])),
            ];
            let rest = [Span::styled("▌ ", ink(theme.sweep[1])), Span::raw("     ")];
            raised(
                wrap(
                    &[Span::styled(title.clone(), ink(theme.fg))],
                    width,
                    &head,
                    &rest,
                    Fold::Words,
                ),
                theme,
            )
        }
        Item::Text(text) => indent(
            markdown::render(&clean(text), width.saturating_sub(2).max(1), theme),
            Span::raw("  "),
        ),
        Item::Thought(text) => thought(text, key, theme),
        Item::Tool { ok, .. } => {
            let mark = if *ok == Some(true) {
                Span::styled("✓", ink(theme.ok))
            } else {
                Span::styled("✗", bold(theme.err))
            };
            vec![tool(item, mark, width, theme)]
        }
        Item::Image(path) => wrap(
            &[Span::styled(
                path.clone(),
                ink(theme.fg).add_modifier(Modifier::UNDERLINED),
            )],
            width,
            &[Span::styled("  ▣ image  ", bold(theme.sweep[1]))],
            &[Span::raw("           ")],
            Fold::Anywhere,
        ),
        Item::Notice(text) => notice(text, width, theme),
        Item::Error(text) => {
            let text = clean(text);
            let spans = |line: &str| [Span::styled(line.to_string(), ink(theme.err))];
            let bar = [Span::styled("  ✗ ", bold(theme.err))];
            let rest = [Span::raw("    ")];
            text.lines()
                .enumerate()
                .flat_map(|(n, line)| {
                    let first = if n == 0 { &bar } else { &rest };
                    wrap(&spans(line), width, first, &rest, Fold::Words)
                })
                .collect()
        }
        Item::Sent {
            role,
            provider,
            model,
            title,
        } => {
            let color = theme.provider(*provider);
            let head = Line::from(vec![
                Span::styled("  ◢◤ ", ink(color)),
                Span::styled("sent ", ink(theme.muted)),
                Span::styled(format!("{} {role}", glyph(*provider)), bold(color)),
                Span::styled(
                    format!("  {}", seat(*provider, model.as_deref())),
                    ink(theme.faint),
                ),
            ]);
            let bar = [Span::styled("  │ ", ink(color.mix(theme.bg, 0.4)))];
            let text = [Span::styled(title.clone(), ink(theme.fg))];
            let mut lines = vec![head];
            lines.extend(wrap(&text, width, &bar, &bar, Fold::Words));
            lines
        }
        Item::Back {
            role,
            provider,
            status,
            took,
            summary,
        } => {
            let color = theme.provider(*provider);
            let head = Line::from(vec![
                Span::raw("  "),
                verdict(*status, theme),
                Span::styled(format!(" {} {role}", glyph(*provider)), bold(color)),
                Span::styled(
                    format!("  reported back after {}", clock(*took)),
                    ink(theme.muted),
                ),
            ]);
            let bar = Span::styled("  │ ", ink(color.mix(theme.bg, 0.4)));
            let mut report =
                markdown::render(&clean(summary), width.saturating_sub(4).max(1), theme);
            if report.len() > MAX_REPORT {
                let more = report.len() - MAX_REPORT;
                report.truncate(MAX_REPORT);
                report.push(Line::styled(
                    format!("… {more} more lines, Tab to see the whole lane"),
                    ink(theme.faint),
                ));
            }
            let mut lines = vec![head];
            lines.extend(indent(report, bar));
            lines
        }
        Item::TurnEnd(took) => vec![Line::from(vec![
            Span::styled("  ◢◤ ", ink(theme.sweep[0].mix(theme.bg, 0.3))),
            Span::styled(format!("beres in {}", clock(*took)), ink(theme.faint)),
        ])],
    }
}

fn prompt(text: &str, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let bar = [Span::styled("▌ ", ink(theme.sweep[0]))];
    let lines = text
        .lines()
        .flat_map(|line| {
            let style = ink(theme.fg).add_modifier(Modifier::BOLD);
            let text = [Span::styled(line.to_string(), style)];
            wrap(&text, width, &bar, &bar, Fold::Words)
        })
        .collect();
    raised(lines, theme)
}

fn raised(lines: Vec<Line<'static>>, theme: &Theme) -> Vec<Line<'static>> {
    let style = Style::new().bg(theme.raised.into());
    lines.into_iter().map(|line| line.style(style)).collect()
}

fn indent(lines: Vec<Line<'static>>, by: Span<'static>) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|mut line| {
            line.spans.insert(0, by.clone());
            line
        })
        .collect()
}

fn thought(text: &str, key: CacheKey, theme: &Theme) -> Vec<Line<'static>> {
    let style = ink(theme.faint).add_modifier(Modifier::ITALIC);
    if !key.thoughts {
        let first = one_line(text);
        let room = key.width.saturating_sub(4);
        return vec![Line::styled(
            format!("  ∴ {}", truncate(&first, room)),
            style,
        )];
    }
    let bar = [Span::styled("  ∴ ", style)];
    clean(text)
        .trim()
        .lines()
        .flat_map(|line| {
            let text = [Span::styled(line.to_string(), style)];
            wrap(&text, key.width, &bar, &bar, Fold::Words)
        })
        .collect()
}

/// Engine text: command output, warnings, diffs. Layout is kept as sent.
fn notice(text: &str, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let text = clean(text);
    let text = text.trim_end();
    let diff = text.contains("\n@@ ") || text.starts_with("@@ ");
    let bar = [Span::styled("  ┆ ", ink(theme.line))];
    let all: Vec<&str> = text.lines().collect();
    all.iter()
        .enumerate()
        .flat_map(|(n, line)| {
            let titled =
                !line.starts_with(' ') && all.get(n + 1).is_some_and(|l| l.starts_with("  "));
            let span = if diff {
                markdown::diff_line(line, theme)
            } else if titled {
                Span::styled(
                    (*line).to_string(),
                    ink(theme.sweep[1]).add_modifier(Modifier::BOLD),
                )
            } else {
                Span::styled((*line).to_string(), ink(theme.muted))
            };
            wrap(&[span], width, &bar, &bar, Fold::Words)
        })
        .collect()
}

/// `  ✎ Edit  src/main.rs ········ ✓`
fn tool(item: &Item, mark: Span<'static>, room: usize, theme: &Theme) -> Line<'static> {
    let Item::Tool {
        name, detail, ok, ..
    } = item
    else {
        return Line::default();
    };
    let name = truncate(name, 24);
    let used = 2 + 2 + width(&name) + 2;
    let detail = truncate(detail, room.saturating_sub(used + 6));
    let dots = room.saturating_sub(used + width(&detail) + 3);
    let bright = if ok.is_none() { theme.fg } else { theme.muted };
    Line::from(vec![
        Span::styled(
            format!("  {} ", tool_glyph(&name)),
            ink(theme.sweep[2].mix(theme.bg, 0.25)),
        ),
        Span::styled(name, ink(bright).add_modifier(Modifier::BOLD)),
        Span::styled(format!("  {detail} "), ink(bright)),
        Span::styled("·".repeat(dots), ink(theme.line)),
        Span::raw(" "),
        mark,
    ])
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::KeyCode;

    use super::*;
    use crate::{
        event::{AgentEvent, EngineEvent, LaneStatus},
        tui::testing::*,
    };

    fn text(text: &str) -> AgentEvent {
        AgentEvent::Text { text: text.into() }
    }

    fn start(name: &str, detail: &str) -> AgentEvent {
        AgentEvent::ToolStart {
            id: name.into(),
            name: name.into(),
            detail: detail.into(),
        }
    }

    #[test]
    fn a_whole_turn_reads_top_to_bottom() {
        let (mut app, now) = app();
        send(&mut app, "fix it\nplease", now);
        for event in [
            AgentEvent::Thought {
                text: "first\nsecond".into(),
            },
            start("Read", "src/main.rs"),
            AgentEvent::ToolEnd {
                id: "Read".into(),
                ok: true,
            },
            start("Bash", "false"),
            AgentEvent::ToolEnd {
                id: "Bash".into(),
                ok: false,
            },
            start("Grep", "x"),
            text("## Done\nall **good**"),
            AgentEvent::Image {
                path: "out/a.png".into(),
            },
        ] {
            agent(&mut app, 0, event, now);
        }
        open(&mut app, 1, "tukang", now);
        close(&mut app, 1, LaneStatus::Done, now + secs(3));
        let view = screen(&app, 90, 50, now);
        let mut from = 0;
        for part in [
            "┆ boot warning",
            "▌ fix it",
            "▌ please",
            "✺ mandor  Claude Code · opus",
            "∴ first second",
            "◎ Read  src/main.rs ···",
            "· ✓",
            "❯ Bash  false ···",
            "· ✗",
            "⌕ Grep  x ···",
            "⣷",
            "◢ Done",
            "all good",
            "▣ image  out/a.png",
            "◢◤ sent ▲ tukang  Antigravity · m1",
            "│ the job",
            "✓ ▲ tukang  reported back after 0:03",
            "│ the report",
        ] {
            let at = view[from..].find(part);
            assert!(at.is_some(), "{part} is missing or early\n{view}");
            from += at.unwrap();
        }
    }

    #[test]
    fn the_end_of_a_turn_is_marked() {
        let (mut app, now) = app();
        send(&mut app, "go", now);
        app.on_event(EngineEvent::TurnFinished { error: None }, now + secs(64));
        assert!(screen(&app, 80, 24, now).contains("beres in 1:04"));
        send(&mut app, "go", now);
        let error = Some("no credit\ntop up first".into());
        app.on_event(EngineEvent::TurnFinished { error }, now);
        let view = screen(&app, 80, 30, now);
        assert!(view.contains("✗ no credit") && view.contains("    top up first"));
    }

    #[test]
    fn thinking_unfolds() {
        let (mut app, now) = app();
        let thought = AgentEvent::Thought {
            text: "first\nsecond".into(),
        };
        agent(&mut app, 0, thought, now);
        assert!(!screen(&app, 80, 24, now).contains("∴ second"));
        ctrl(&mut app, 't', now);
        assert!(screen(&app, 80, 24, now).contains("∴ second"));
    }

    #[test]
    fn a_worker_has_its_own_transcript() {
        let (mut app, now) = app();
        open(&mut app, 1, "tukang", now);
        agent(&mut app, 1, text("only here"), now);
        assert!(!screen(&app, 80, 24, now).contains("  only here\n"));
        press(&mut app, KeyCode::Tab, now);
        let view = screen(&app, 80, 24, now);
        for part in ["mandor ▸ ▲ tukang", "▌ job  the job", "only here"] {
            assert!(view.contains(part), "{part}\n{view}");
        }
    }

    #[test]
    fn terminal_sequences_never_reach_the_screen() {
        let (mut app, now) = app();
        let evil = "\x1b]0;pwned\x07\x1b[2J\x1b[31mok\u{9b}1m\u{202e}!";
        send(&mut app, "go", now);
        for event in [
            text(evil),
            AgentEvent::Thought { text: evil.into() },
            start(evil, evil),
            AgentEvent::Image { path: evil.into() },
            AgentEvent::Notice { text: evil.into() },
            AgentEvent::Model { name: evil.into() },
        ] {
            agent(&mut app, 0, event, now);
        }
        app.on_event(EngineEvent::Notice { text: evil.into() }, now);
        app.on_event(
            EngineEvent::LaneOpened {
                lane: 1,
                role: evil.into(),
                provider: ProviderId::Kiro,
                model: Some(evil.into()),
                title: evil.into(),
            },
            now,
        );
        app.on_event(
            EngineEvent::LaneClosed {
                lane: 1,
                status: LaneStatus::Done,
                summary: evil.into(),
            },
            now,
        );
        let error = Some(evil.into());
        app.on_event(EngineEvent::TurnFinished { error }, now);
        app.show_thoughts = true;
        let view = screen(&app, 120, 60, now);
        assert!(view.contains("ok!"));
        for bad in ["pwned", "[2J", "[31m", "\x1b", "\u{9b}", "\u{202e}"] {
            assert!(!view.contains(bad), "{bad:?}\n{view}");
        }
    }

    #[test]
    fn long_reports_are_cut_with_a_note() {
        let (mut app, now) = app();
        open(&mut app, 1, "tukang", now);
        let summary = (0..30).map(|n| format!("- {n}\n")).collect();
        app.on_event(
            EngineEvent::LaneClosed {
                lane: 1,
                status: LaneStatus::Done,
                summary,
            },
            now,
        );
        assert!(screen(&app, 80, 40, now).contains("… 18 more lines"));
    }

    #[test]
    fn notices_keep_their_layout_and_diffs_get_colour() {
        let (mut app, now) = app();
        for text in [
            "Crew\n  mandor  claude",
            "--- a\n+++ b\n@@ -1 +1 @@\n-x\n+y",
        ] {
            app.on_event(EngineEvent::Notice { text: text.into() }, now);
        }
        assert!(screen(&app, 80, 24, now).contains("┆   mandor  claude"));
        let green = frame(&app, 80, 24, now)
            .content
            .iter()
            .any(|cell| cell.symbol() == "y" && cell.fg == app.theme.ok.into());
        assert!(green);
    }

    #[test]
    fn the_tail_stays_in_view_unless_scrolled_up() {
        let (mut app, now) = app();
        for n in 0..50 {
            agent(&mut app, 0, text(&format!("line {n}\n")), now);
        }
        assert!(screen(&app, 80, 24, now).contains("line 49"));
        press(&mut app, KeyCode::PageUp, now);
        let before = screen(&app, 80, 24, now);
        assert!(!before.contains("line 49") && before.contains("more, End to follow"));
        let top = |view: &str| view.lines().nth(3).map(str::to_string);
        agent(&mut app, 0, text("fresh\n"), now);
        assert_eq!(top(&screen(&app, 80, 24, now)), top(&before));
        press(&mut app, KeyCode::End, now);
        assert!(screen(&app, 80, 24, now).contains("fresh"));
    }

    #[test]
    fn blocks_are_folded_once() {
        let (mut app, now) = app();
        agent(&mut app, 0, text("hello"), now);
        let entry = |app: &App| folded(app, app.mandor().entries.last().unwrap(), 40, now);
        assert!(Rc::ptr_eq(&entry(&app), &entry(&app)));
        let old = entry(&app);
        agent(&mut app, 0, text(" there"), now);
        assert_eq!(entry(&app)[0].to_string(), "  hello there");
        app.theme = Theme::named("kopi");
        assert!(!Rc::ptr_eq(&entry(&app), &old));
    }
}
