//! The conversation pane: folds a lane's blocks into lines and draws the visible ones. Every block
//! has a mark in the first column and its text two cells in.

use std::rc::Rc;

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Widget},
};

use super::{
    crew::verdict,
    markdown,
    state::{App, CacheKey, Entry, Item, Lane, Scroll},
    text::{Fold, clean, clock, one_line, put, truncate, width, wrap},
    theme::{ERR, FG, MUTED, OK, PURPLE, bold, ink},
};

/// Prose wider than this is hard to read.
const MAX_WIDTH: usize = 110;
/// Lines of a worker's report shown in the mandor's transcript.
const MAX_REPORT: usize = 12;
/// The column of marks.
const INDENT: &str = "  ";

/// Draws a lane's transcript, keeping the tail in view unless scrolled up.
pub fn draw(app: &App, lane: &Lane, area: Rect, buf: &mut Buffer) {
    let key = CacheKey {
        width: usize::from(area.width).min(MAX_WIDTH),
        thoughts: app.show_thoughts,
    };
    let mut blocks: Vec<Rc<Vec<Line<'static>>>> = Vec::with_capacity(lane.entries.len() * 2);
    let blank = Rc::new(vec![Line::default()]);
    let mut before: Option<&Item> = None;
    for entry in &lane.entries {
        if gap(before, &entry.item) {
            blocks.push(Rc::clone(&blank));
        }
        blocks.push(folded(entry, key));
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
        put(buf, area, area.x, y, line);
    }
    let below = max_top - top;
    if below > 0 {
        let text = format!(" ↓ {below} more, End to follow ");
        let size = (width(&text) as u16).min(area.width);
        let at = Rect::new(area.right() - size, area.bottom() - 1, size, 1);
        Clear.render(at, buf);
        put(buf, at, at.x, at.y, &Line::styled(text, ink(PURPLE)));
    }
}

/// Tool calls and the workers sent off together stay in one block.
const fn gap(before: Option<&Item>, item: &Item) -> bool {
    !matches!(
        (before, item),
        (None, _)
            | (Some(Item::Tool { .. }), Item::Tool { .. })
            | (Some(Item::Sent { .. }), Item::Sent { .. })
    )
}

/// A block's lines, folded again only when its content, the width or the view changed.
fn folded(entry: &Entry, key: CacheKey) -> Rc<Vec<Line<'static>>> {
    let mut cache = entry.cache.borrow_mut();
    match &*cache {
        Some((at, lines)) if *at == key => Rc::clone(lines),
        _ => {
            let lines = Rc::new(fold(&entry.item, key));
            *cache = Some((key, Rc::clone(&lines)));
            lines
        }
    }
}

fn fold(item: &Item, key: CacheKey) -> Vec<Line<'static>> {
    let width = key.width;
    let blank = || Span::raw(INDENT);
    match item {
        Item::User(text) => marked(Span::styled("❯ ", bold(PURPLE)), text, bold(FG), width),
        Item::Text(text) => prose(text, width),
        Item::Thought(text) => {
            let style = ink(MUTED).add_modifier(Modifier::ITALIC);
            let text = if key.thoughts {
                clean(text).trim().to_string()
            } else {
                truncate(&one_line(text), width.saturating_sub(INDENT.len()))
            };
            marked(blank(), &text, style, width)
        }
        Item::Tool {
            name, detail, ok, ..
        } => {
            let mark = match ok {
                None => Span::styled("● ", ink(PURPLE)),
                Some(true) => Span::styled("✓ ", ink(OK)),
                Some(false) => Span::styled("✗ ", ink(ERR)),
            };
            let name = truncate(name, 24);
            let room = width.saturating_sub(INDENT.len() + name.chars().count() + 2);
            vec![Line::from(vec![
                mark,
                Span::styled(name, ink(FG)),
                Span::styled(format!("  {}", truncate(detail, room)), ink(MUTED)),
            ])]
        }
        Item::Image(path) => wrap(
            &[Span::styled(
                path.clone(),
                ink(FG).add_modifier(Modifier::UNDERLINED),
            )],
            width,
            &[Span::styled("  Image  ", ink(MUTED))],
            &[Span::raw("         ")],
            Fold::Anywhere,
        ),
        Item::Notice(text) => notice(text, width),
        Item::Error(text) => marked(Span::styled("✗ ", bold(ERR)), &clean(text), ink(ERR), width),
        Item::Sent { role, seat, title } => wrap(
            &[
                Span::styled(format!("{role}  "), bold(FG)),
                Span::styled(title.clone(), ink(FG)),
                Span::styled(format!("  {seat}"), ink(MUTED)),
            ],
            width,
            &[Span::styled("→ ", ink(PURPLE))],
            &[blank()],
            Fold::Words,
        ),
        Item::Back {
            role,
            status,
            took,
            summary,
        } => {
            let mut lines = vec![Line::from(vec![
                verdict(*status),
                Span::styled(format!(" {role}"), bold(FG)),
                Span::styled(format!("  {}", clock(*took)), ink(MUTED)),
            ])];
            let mut report = prose(summary, width);
            if report.len() > MAX_REPORT {
                let more = report.len() - MAX_REPORT;
                report.truncate(MAX_REPORT);
                report.push(Line::styled(
                    format!("  … {more} more lines, Tab to see them all"),
                    ink(MUTED),
                ));
            }
            lines.extend(report);
            lines
        }
        Item::TurnEnd(took) => vec![Line::styled(
            format!("  Done in {}", clock(*took)),
            ink(MUTED),
        )],
    }
}

/// Agent markdown.
fn prose(text: &str, width: usize) -> Vec<Line<'static>> {
    let mut lines = markdown::render(&clean(text), width.saturating_sub(INDENT.len()).max(1));
    for line in &mut lines {
        line.spans.insert(0, Span::raw(INDENT));
    }
    lines
}

/// Plain text with a mark in front of its first line.
fn marked(mark: Span<'static>, text: &str, style: Style, width: usize) -> Vec<Line<'static>> {
    let rest = Span::raw(INDENT);
    text.lines()
        .enumerate()
        .flat_map(|(n, line)| {
            let first = if n == 0 { &mark } else { &rest };
            wrap(
                &[Span::styled(line.to_string(), style)],
                width,
                std::slice::from_ref(first),
                std::slice::from_ref(&rest),
                Fold::Words,
            )
        })
        .collect()
}

/// Engine text: command output, warnings, diffs. Layout is kept as sent.
fn notice(text: &str, width: usize) -> Vec<Line<'static>> {
    let text = clean(text);
    let text = text.trim_end();
    let diff = text.contains("\n@@ ") || text.starts_with("@@ ");
    let all: Vec<&str> = text.lines().collect();
    all.iter()
        .enumerate()
        .flat_map(|(n, line)| {
            let titled =
                !line.starts_with(' ') && all.get(n + 1).is_some_and(|l| l.starts_with("  "));
            let span = if diff {
                markdown::diff_line(line)
            } else if titled {
                Span::styled((*line).to_string(), bold(FG))
            } else {
                Span::styled((*line).to_string(), ink(MUTED))
            };
            let bar = [Span::raw(INDENT)];
            wrap(&[span], width, &bar, &bar, Fold::Words)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::KeyCode;

    use super::*;
    use crate::{
        config::ProviderId,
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
            "  boot warning",
            "❯ fix it",
            "  please",
            "  first second",
            "✓ Read  src/main.rs",
            "✗ Bash  false",
            "● Grep  x",
            "  Done",
            "  all good",
            "  Image  out/a.png",
            "→ tukang  the job  antigravity:m1",
            "✓ tukang  0:03",
            "  the report",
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
        assert!(screen(&app, 80, 24, now).contains("  Done in 1:04"));
        send(&mut app, "go", now);
        let error = Some("no credit\ntop up first".into());
        app.on_event(EngineEvent::TurnFinished { error }, now);
        let view = screen(&app, 80, 30, now);
        assert!(view.contains("✗ no credit") && view.contains("   top up first"));
    }

    #[test]
    fn thinking_unfolds() {
        let (mut app, now) = app();
        let thought = AgentEvent::Thought {
            text: "first\nsecond".into(),
        };
        agent(&mut app, 0, thought, now);
        assert!(!screen(&app, 80, 24, now).contains("   second"));
        ctrl(&mut app, 't', now);
        assert!(screen(&app, 80, 24, now).contains("   second"));
    }

    #[test]
    fn a_worker_has_its_own_transcript() {
        let (mut app, now) = app();
        open(&mut app, 1, "tukang", now);
        agent(&mut app, 1, text("only here"), now);
        assert!(!screen(&app, 80, 24, now).contains("  only here\n"));
        press(&mut app, KeyCode::Tab, now);
        let view = screen(&app, 80, 24, now);
        for part in [
            "tukang  antigravity:m1",
            "❯ the job",
            "only here",
            "Esc goes back",
        ] {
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
                name: evil.into(),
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
    fn notices_keep_their_layout_and_diffs_stand_out() {
        let (mut app, now) = app();
        for text in [
            "Crew\n  mandor  claude",
            "--- a\n+++ b\n@@ -1 +1 @@\n-x\n+y",
        ] {
            app.on_event(EngineEvent::Notice { text: text.into() }, now);
        }
        assert!(screen(&app, 80, 24, now).contains("     mandor  claude"));
        let bright = frame(&app, 80, 24, now)
            .content
            .iter()
            .any(|cell| cell.symbol() == "y" && cell.fg == FG);
        assert!(bright);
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
        let mut key = CacheKey {
            width: 40,
            thoughts: false,
        };
        let entry = |app: &App, key| folded(app.mandor().entries.last().unwrap(), key);
        assert!(Rc::ptr_eq(&entry(&app, key), &entry(&app, key)));
        let old = entry(&app, key);
        agent(&mut app, 0, text(" there"), now);
        assert_eq!(entry(&app, key)[0].to_string(), "  hello there");
        key.width = 30;
        assert!(!Rc::ptr_eq(&entry(&app, key), &old));
    }
}
